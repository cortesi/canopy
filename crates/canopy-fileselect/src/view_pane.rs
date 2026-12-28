//! The view pane: choosing and loading what it shows, scrolling it, the
//! search bar above the text view, focusing it, and the view alone.

use std::{
    fs, iter,
    path::{Path, PathBuf},
};

use canopy::{
    Context, NodeId, ViewContext,
    commands::CommandStatus,
    desktop::Clip,
    error::{Error, Result},
    geom::Point,
    input::NavIntent,
    layout::{LayoutOverride, ScrollDirection, ScrollOp},
    runtime::NoticePost,
};
use canopy_markdown::{DocumentInput, Markdown, ViewType};
use canopy_widgets::{
    Container, Editor, ImageView, TabBar, TableReader,
    editor::{EditorConfig, Interaction, WrapMode},
    highlight::{Highlighter, SyntectHighlighter},
    is_svg_path,
};

use crate::{
    FileSelect,
    animated_pane::AnimatedImagePane,
    copied_image,
    embeds::HostedReader,
    entry::{self, Entry, EntryView, FileText, Listing, ViewContent, view_entry},
    find,
    host::PaneKeys,
    listing::ListingColumn,
    mount::Nodes,
    paged_pane::PagedImagePane,
    path::{display_path, file_name},
    preview::{MediaStatus, PlaybackAudio, PreviewKind, PreviewParams},
    strip_pane::FilmstripPane,
    trail,
    view::PaneLayout,
    view_loader::pane_for_kind,
    views::{Subject, View},
};

/// Syntax name that means the text has no syntax of its own.
const PLAIN_TEXT: &str = "Plain Text";

/// Placeholder shown in place of a directory with no entries.
const EMPTY_PLACEHOLDER: &str = "<empty>";
/// Placeholder shown in the parent column when browsing the filesystem root.
const ROOT_PLACEHOLDER: &str = "<root>";
/// Placeholder of a current listing that shows only changed entries and has
/// none.
const NO_CHANGES_PLACEHOLDER: &str = "<no changes>";

/// Extensions viewed as images. An SVG drawing renders as one.
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "svg"];
/// Largest image file decoded for a view, or for a host's pin of one.
///
/// Canopy also limits decoded pixels and builds sampling tables from a
/// thumbnail, so compressed files cannot require unbounded view storage.
pub const IMAGE_VIEW_LIMIT: u64 = 16 * 1024 * 1024;

/// The pane that shows the view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ViewPane {
    /// File text or a message.
    Text,
    /// A terminal Markdown document.
    Markdown,
    /// A delimited file read as a table.
    Table,
    /// A directory's entries.
    Listing,
    /// An image.
    Image,
    /// An animated image (GIF or animated WebP).
    Animated,
    /// A multi-page visual document (PDF, comics, etc.).
    Paged,
    /// A multi-frame visual contact sheet (video, etc.).
    Strip,
    /// A pane the host attached: the active tab's, or a provided view's.
    Attached,
}

/// The active media pane targeted by playback/frame commands and queries.
#[derive(Clone, Copy)]
enum ActiveMediaPane {
    Animated(NodeId),
    Strip(NodeId),
}

/// Copy the image a file holds, within the bound the view decodes.
fn copy_image(context: &mut dyn Context, path: &Path) -> Result<()> {
    if !viewable_image(path) {
        return context.notify(NoticePost::warning("the image is too large to copy"));
    }
    let image = copied_image::read(path).map_err(|error| Error::app(format!("copy: {error}")))?;
    context.copy(image)?;
    let name = file_name(path);
    context.notify(NoticePost::info(format!("copied image {name}")))
}

/// Return whether a path names an image by its extension.
fn has_image_extension(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        IMAGE_EXTENSIONS.contains(&extension.to_string_lossy().to_ascii_lowercase().as_str())
    })
}

/// Return whether the view shows `path` as an image.
pub(crate) fn viewable_image(path: &Path) -> bool {
    // Decoding is bounded the way the text view is.
    has_image_extension(path)
        && fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() <= IMAGE_VIEW_LIMIT)
}

impl FileSelect {
    /// Restore the directory this browser opened at.
    pub fn reset(&mut self, context: &mut dyn Context) -> Result<()> {
        self.navigate_to(self.initial_dir.clone(), None, self.initial_trail.clone())?;
        self.sync_panes(context)
    }

    /// Return whether find, the view search, or the listing view is live
    /// to reset.
    pub(crate) fn resettable(&self) -> bool {
        self.find.is_some() || !self.search.is_empty() || self.listing_resettable()
    }

    /// Return whether the listing shows other than its saved options: a
    /// live option value, or an overlay such as the order of flat style.
    fn listing_resettable(&self) -> bool {
        self.listing_options_live() || self.listing_overlaid()
    }

    /// Return the browser to its baseline: no find or search, and the
    /// listing as its saved options set it.
    ///
    /// The listing options lose their live values, and an overlay such as
    /// the order of flat style goes. Only a listing off its baseline reloads,
    /// so clearing a view search alone leaves the view where it is scrolled.
    pub(crate) fn reset_baseline(&mut self, context: &mut dyn Context) -> Result<()> {
        while self.find.is_some() {
            self.leave_find(context)?;
        }
        if !self.search.is_empty() {
            self.clear_search(context)?;
        }
        if !self.listing_resettable() {
            return Ok(());
        }
        self.view.return_directory = None;
        self.revert_listing_options(context)?;
        // The revert applied the options. An overlay that it left, such as
        // flat style's order, goes now.
        if self.listing_overlaid() {
            self.restore_listing_options(context)?;
        }
        Ok(())
    }

    /// Return whether focus is on or inside the view region, which gives
    /// the view the navigation keys.
    pub(crate) fn view_has_keys(&self, context: &dyn ViewContext) -> bool {
        self.nodes
            .is_some_and(|nodes| context.is_on_focus_path(nodes.region))
    }

    /// Return whether the view has the navigation keys, or takes them as
    /// the open modal closes. A picker of the host holds the focus itself, so
    /// it asks this for the side that the user works in.
    #[must_use]
    pub fn view_keeps_keys(&self, context: &dyn ViewContext) -> bool {
        self.nodes
            .is_some_and(|nodes| context.keeps_focus(nodes.region))
    }

    /// Return whether focus is on or inside the tabs region of split mode,
    /// which gives the persistent tabs the keys.
    pub(crate) fn tabs_have_keys(&self, context: &dyn ViewContext) -> bool {
        self.nodes
            .is_some_and(|nodes| context.is_on_focus_path(nodes.tabs_region))
    }

    /// Return the node that takes the keys while the tabs region has them:
    /// its pane, when it takes the keys itself, and the region otherwise.
    fn tabs_focus_target(&self) -> Result<NodeId> {
        let region = self.nodes()?.tabs_region;
        Ok(self
            .tabs_pane()
            .filter(|pane| pane.keys == PaneKeys::Own)
            .map_or(region, |pane| pane.node))
    }

    /// Give the tabs region of split mode the keys, or the view while it
    /// does not show.
    pub(crate) fn give_tabs_keys(&mut self, context: &mut dyn Context) -> Result<()> {
        // A move of the keys replaces any that a layout change left waiting.
        self.pending_keys = None;
        if !self.split_shown_now() {
            return self.give_view_keys(context);
        }
        let target = self.tabs_focus_target()?;
        context.focus_when_admitted(target)
    }

    /// Show the tabs region while split mode has a tab, with the pane of its
    /// active tab, and hide it otherwise.
    fn sync_tabs_region(&mut self, context: &mut dyn Context) -> Result<()> {
        let shown = self.split_shown_now();
        // A region that stays hidden needs nothing, which keeps the view's
        // updates outside split mode as cheap as they were.
        if !shown && !self.tabs_region_shown {
            return Ok(());
        }
        let nodes = self.nodes()?;
        context.set_hidden(nodes.tabs_region, !shown)?;
        self.tabs_region_shown = shown;
        if !shown {
            return Ok(());
        }
        let pane = self.tabs_pane().map(|pane| pane.node);
        for node in self.tabs.all().map(|pane| pane.node) {
            context.set_hidden(node, Some(node) != pane)?;
        }
        self.sync_column_bar(context)?;
        // As the view region does, the tabs region takes focus only while
        // no pane takes the keys itself, so focus repair passes it on.
        let target = self.tabs_focus_target()?;
        let focusable = target == nodes.tabs_region;
        context.update(nodes.tabs_region, |region: &mut Container| {
            region.set_focusable(focusable);
        })?;
        // A tab that now shows takes focus from the region that held it.
        if context.focused_node() == Some(nodes.tabs_region) && target != nodes.tabs_region {
            context.set_focus(target)?;
        }
        Ok(())
    }

    /// Show the persistent tabs on the tab bar of split mode while there are
    /// two or more, and mark the frame of the tabs region while its pane
    /// holds unsaved changes. A lone tab leaves no choice, so its bar hides.
    pub(crate) fn sync_column_bar(&self, context: &mut dyn Context) -> Result<()> {
        if self.tabs_region_shown {
            let tabs = self.column_bar_tabs();
            let active = self.tabs.active.saturating_sub(1);
            let bar = self.nodes()?.tabs_bar;
            context.set_hidden(bar, tabs.len() < 2)?;
            context.update(bar, |bar: &mut TabBar| {
                bar.set_tabs_with_icons(tabs, active);
            })?;
        }
        self.sync_frame_labels(context)
    }

    /// Return the reader that a host mounts, the browser serves, and that
    /// has the keys, such as the rendered view of an audio editor.
    fn keyed_hosted_reader(&self, context: &dyn ViewContext) -> Option<&HostedReader> {
        self.hosted_readers
            .iter()
            .find(|hosted| context.is_on_focus_path(hosted.node))
    }

    /// Return the file of the reader served through [`Self::serve_reader`] that
    /// currently has the keys, such as the rendered view of an audio editor.
    pub fn served_file(&self, context: &dyn ViewContext) -> Option<PathBuf> {
        self.keyed_hosted_reader(context)
            .map(|hosted| hosted.path.clone())
    }

    /// Return the Markdown reader that has the keys: a reader that the
    /// browser serves for a host, or else the view's own while it shows.
    fn keyed_reader(&self, context: &dyn ViewContext) -> Result<Option<NodeId>> {
        if let Some(hosted) = self.keyed_hosted_reader(context) {
            return Ok(Some(hosted.node));
        }
        Ok((self.view_pane == ViewPane::Markdown).then_some(self.nodes()?.markdown))
    }

    /// Return whether the reader, table, paged viewer, or inspected strip
    /// selects an item for [`FileSelect::item_status`].
    pub(crate) fn view_selects(&self, context: &dyn ViewContext) -> Result<bool> {
        if let Some(reader) = self.keyed_reader(context)? {
            return context.with_widget(reader, |reader: &Markdown| reader.has_item(context));
        }
        match self.view_pane {
            ViewPane::Animated => context
                .with_widget(self.nodes()?.animated, |pane: &AnimatedImagePane| {
                    Ok(pane.has_current_image())
                }),
            ViewPane::Paged => context.with_widget(self.nodes()?.paged, |pane: &PagedImagePane| {
                Ok(pane.has_current_image())
            }),
            ViewPane::Strip => context.with_widget(self.nodes()?.strip, |pane: &FilmstripPane| {
                Ok(pane.has_current_image(context))
            }),
            _ => self.table_selects(context),
        }
    }

    /// Copy the path of the file that has the keys, with the home directory
    /// as `~`, for [`FileSelect::copy_path`].
    pub(crate) fn copy_path_content(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Some(file) = &self.fixed_file {
            return context.copy(file.name.as_str());
        }
        let path = self.served_file(context).unwrap_or_else(|| {
            self.selected_entry().map_or_else(
                || self.current_dir().to_path_buf(),
                |entry| entry.path.clone(),
            )
        });
        let path = display_path(&path);
        context.copy(path.as_str())?;
        context.notify(NoticePost::info(format!("copied {path}")))
    }

    /// Copy the item selected in the view, for [`FileSelect::copy_item`].
    pub(crate) fn copy_item_content(&mut self, context: &mut dyn Context) -> Result<()> {
        if self.item_status(context)? != CommandStatus::Enabled {
            return context.notify(NoticePost::warning("nothing selected in the view"));
        }
        if let Some(reader) = self.keyed_reader(context)? {
            return context.with_widget_mut(reader, |reader: &mut Markdown, context| {
                reader.copy_item(context)
            });
        }
        if let Some(text) = self.table_cell_text(context)? {
            context.copy(text)?;
            return context.notify(NoticePost::info("copied the cell"));
        }
        let copied = match self.view_pane {
            ViewPane::Animated => context
                .with_widget(self.nodes()?.animated, |pane: &AnimatedImagePane| {
                    Ok(pane.current_image())
                })?
                .map(|rgba| (rgba, "copied the frame")),
            ViewPane::Paged => context
                .with_widget(self.nodes()?.paged, |pane: &PagedImagePane| {
                    Ok(pane.current_image())
                })?
                .map(|rgba| (rgba, "copied the page")),
            ViewPane::Strip => context
                .with_widget(self.nodes()?.strip, |pane: &FilmstripPane| {
                    Ok(pane.current_image(context))
                })?
                .map(|rgba| (rgba, "copied the frame")),
            _ => None,
        };
        if let Some((rgba, notice)) = copied {
            context.copy(Clip::Image {
                width: rgba.width(),
                height: rgba.height(),
                rgba: rgba.into_raw(),
            })?;
            return context.notify(NoticePost::info(notice));
        }
        Ok(())
    }

    /// Return the text of the cell that a table in the view selects.
    pub(crate) fn table_cell_text(&self, context: &dyn ViewContext) -> Result<Option<String>> {
        if self.view_pane != ViewPane::Table {
            return Ok(None);
        }
        context.with_widget(self.nodes()?.table, |reader: &TableReader| {
            Ok(reader.selected_text())
        })
    }

    /// Return whether a table shows and selects a cell.
    pub(crate) fn table_selects(&self, context: &dyn ViewContext) -> Result<bool> {
        if self.view_pane != ViewPane::Table {
            return Ok(false);
        }
        context.with_widget(self.nodes()?.table, |reader: &TableReader| {
            Ok(reader.interacting())
        })
    }

    /// Return whether a step of `nav` moves the text selection or the block
    /// cursor of the Markdown view that shows.
    pub(crate) fn markdown_claims(
        &self,
        context: &dyn ViewContext,
        nav: NavIntent,
    ) -> Result<bool> {
        if self.view_pane != ViewPane::Markdown {
            return Ok(false);
        }
        context.with_widget(self.nodes()?.markdown, |reader: &Markdown| {
            Ok(reader.claims(nav))
        })
    }

    /// Return whether a host should pan the viewer instead of leaving it
    /// when the user presses Left.
    pub fn view_claims_left(&self, context: &dyn Context) -> Result<bool> {
        Ok(self.view_image_zoomed(context)
            || self.table_selects(context)?
            || self.markdown_claims(context, NavIntent::Left)?)
    }

    /// Return whether a step right moves what the user began in the view: a
    /// zoomed image with more to its right, a table's selected cell, or a
    /// Markdown text selection or block cursor. A view that only scrolls
    /// sideways, such as unwrapped text or a wide table, does not take the
    /// step, so the key that moves between the columns never scrolls it.
    pub(crate) fn view_steps_right(&self, context: &dyn ViewContext) -> Result<bool> {
        match self.view_pane {
            ViewPane::Markdown => self.markdown_claims(context, NavIntent::Right),
            ViewPane::Table => self.table_selects(context),
            ViewPane::Image => Ok(context.view_of(self.nodes()?.image).is_some_and(|view| {
                view.scroll.x.saturating_add(view.content_size().w) < view.canvas.w
            })),
            ViewPane::Animated => context
                .with_widget(self.nodes()?.animated, |pane: &AnimatedImagePane| {
                    Ok(pane.can_pan_right(context))
                }),
            ViewPane::Paged => context.with_widget(self.nodes()?.paged, |pane: &PagedImagePane| {
                Ok(pane.can_pan_right(context))
            }),
            ViewPane::Strip => context.with_widget(self.nodes()?.strip, |pane: &FilmstripPane| {
                Ok(pane.can_pan_inspect_right(context))
            }),
            ViewPane::Text | ViewPane::Listing | ViewPane::Attached => Ok(false),
        }
    }

    /// Select in the view, for [`FileSelect::interact`]: the Markdown
    /// reader's objects, a table's cells, or a contact-sheet frame.
    pub(crate) fn interact_content(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Some(node) = self.keyed_media_attached(context) {
            if let Ok(strip) = context.typed_id::<FilmstripPane>(node) {
                let entered = context.with_widget_mut(strip, |pane: &mut FilmstripPane, ctx| {
                    pane.enter_inspect(ctx)
                })?;
                if !entered {
                    context.notify(NoticePost::warning("no frame to inspect"))?;
                }
                return Ok(());
            }
            return context.notify(NoticePost::warning("nothing to select in the view"));
        }
        let nodes = self.nodes()?;
        match self.view_pane {
            ViewPane::Markdown => context
                .with_widget_mut(nodes.markdown, |reader: &mut Markdown, context| {
                    reader.interact(context)
                }),
            ViewPane::Table => {
                context.with_widget_mut(nodes.table, |reader: &mut TableReader, context| {
                    reader.interact(context);
                    Ok(())
                })
            }
            ViewPane::Strip => {
                let entered = context
                    .with_widget_mut(nodes.strip, |pane: &mut FilmstripPane, ctx| {
                        pane.enter_inspect(ctx)
                    })?;
                if !entered {
                    context.notify(NoticePost::warning("no frame to inspect"))?;
                }
                Ok(())
            }
            ViewPane::Text
            | ViewPane::Listing
            | ViewPane::Image
            | ViewPane::Animated
            | ViewPane::Paged
            | ViewPane::Attached => {
                context.notify(NoticePost::warning("nothing to select in the view"))
            }
        }
    }

    /// Copy the file that has the keys, for [`FileSelect::copy_file`].
    pub(crate) fn copy_file_content(&mut self, context: &mut dyn Context) -> Result<()> {
        let (path, name) = if let Some(path) = self.served_file(context) {
            let name = file_name(&path);
            (path, name)
        } else {
            let Some(entry) = self.selected_entry() else {
                return context.notify(NoticePost::warning("nothing to copy"));
            };
            (entry.path.clone(), entry.name.clone())
        };
        // Only a regular file is read: a pipe or a device could block or
        // never end.
        let metadata = fs::metadata(&path).map_err(|error| crate::path::io_error(&path, &error))?;
        if !metadata.is_file() {
            let refusal = if metadata.is_dir() {
                "a directory has no contents to copy"
            } else {
                "not a regular file"
            };
            return context.notify(NoticePost::warning(refusal));
        }
        // A drawing copies as the view shows it: as a picture, or as text.
        if has_image_extension(&path) && !(is_svg_path(&path) && self.view_shown == Some(View::Raw))
        {
            return copy_image(context, &path);
        }
        match entry::read_file_text(&path).map_err(|error| crate::path::io_error(&path, &error))? {
            FileText::Text(text) => {
                context.copy(text)?;
                context.notify(NoticePost::info(format!("copied {name}")))
            }
            FileText::TooLarge => context.notify(NoticePost::warning("too large to copy")),
            FileText::Binary => context.notify(NoticePost::warning("a binary file has no text")),
        }
    }

    /// Return the pane that shows and takes the keys itself: the Markdown
    /// reader, the video contact sheet, or an attached pane such as a terminal.
    fn key_pane(&self) -> Option<NodeId> {
        if self.view_pane == ViewPane::Markdown {
            return self.nodes.map(|nodes| nodes.markdown);
        }
        if self.view_pane == ViewPane::Strip {
            return self.nodes.map(|nodes| nodes.strip);
        }
        if self.view_pane != ViewPane::Attached {
            return None;
        }
        self.shown_attached()
            .filter(|pane| pane.keys == PaneKeys::Own)
            .map(|pane| pane.node)
    }

    /// Return the node that takes the keys while the view has them: a pane
    /// that takes the keys itself, and the region otherwise.
    pub(crate) fn focus_target(&self) -> Result<NodeId> {
        let region = self.nodes()?.region;
        Ok(self.key_pane().unwrap_or(region))
    }

    /// Give the view the navigation keys, once an open modal gives them up.
    pub(crate) fn give_view_keys(&mut self, context: &mut dyn Context) -> Result<()> {
        // A move of the keys replaces any that a layout change left waiting.
        self.pending_keys = None;
        let target = self.focus_target()?;
        if self.fixed_file.is_some()
            && self.view_pane == ViewPane::Strip
            && let Some(player) = context.with_widget(target, |pane: &FilmstripPane| {
                Ok(pane.active_player(context))
            })?
        {
            return context.focus_when_admitted(player);
        }
        context.focus_when_admitted(target)
    }

    /// Give the listing the navigation keys, once an open modal gives them
    /// up. While the layout hides the listing, the view keeps them.
    pub(crate) fn give_listing_keys(&mut self, context: &mut dyn Context) -> Result<()> {
        // A move of the keys replaces any that a layout change left waiting.
        self.pending_keys = None;
        self.refresh_view_location(context);
        self.focus_listing(context)
    }

    /// Focus the listing, or the side pane when two panes hide the listing,
    /// or the view while the view shows alone. An open find shows its results
    /// beside the view and takes the keys.
    pub(crate) fn focus_listing(&mut self, context: &mut dyn Context) -> Result<()> {
        self.pending_keys = None;
        let target = if self.view_only() && self.find.is_none() {
            self.focus_target()?
        } else if self.listing_hidden() && self.find.is_none() {
            self.nodes()?.side
        } else {
            self.nodes()?.root
        };
        context.focus_when_admitted(target)
    }

    /// Return whether the layout shows the view alone.
    pub(crate) fn view_only(&self) -> bool {
        self.pane_layout == PaneLayout::One
    }

    /// Show the columns that the layout and an open find place, after the
    /// layout changes.
    ///
    /// One pane and two panes with a side pane hide the current listing, but
    /// an open find shows its results beside the view, because the find needs
    /// them. A held view search survives the change, and an image reloads,
    /// which fits a zoomed view to its new pane.
    pub(crate) fn sync_layout(&mut self, context: &mut dyn Context) -> Result<()> {
        let nodes = self.nodes()?;
        let current = !self.listing_hidden() && self.find.is_none();
        context.set_hidden(nodes.current, !current)?;
        // A hidden listing gives its keys to the side pane or the view.
        if !current && self.find.is_none() && context.focused_node() == Some(nodes.root) {
            self.focus_listing(context)?;
        }
        if current {
            // Hiding the column cleared its offset.
            context.with_widget_mut(nodes.current, |column: &mut ListingColumn, context| {
                column.reveal_selection(context);
                Ok(())
            })?;
        }
        self.sync_side_columns(context)?;
        self.sync_views(context)?;
        self.wake_host();
        if self.view_pane == ViewPane::Image {
            return self.sync_panes(context);
        }
        Ok(())
    }

    /// Push the current state into the columns and the view.
    ///
    /// An attached pane that holds focus and stops showing, as a terminal
    /// does when the directory changes, gives the listing the keys.
    pub(crate) fn sync_panes(&mut self, context: &mut dyn Context) -> Result<()> {
        let focused = self
            .attached_panes()
            .map(|pane| pane.node)
            .find(|node| context.is_on_focus_path(*node));
        self.show_state(context)?;
        let tabs_pane = self.tabs_pane().map(|pane| pane.node);
        if focused.is_some_and(|node| self.key_pane() != Some(node) && tabs_pane != Some(node)) {
            self.give_listing_keys(context)?;
        }
        Ok(())
    }

    /// Show the current state in the columns and the view.
    pub(crate) fn show_state(&mut self, context: &mut dyn Context) -> Result<()> {
        if self.fixed_file.is_some() {
            return self.show_selected_view(context);
        }
        self.show_listings(context)?;
        self.follow_selection(context);
        self.follow_cover();
        self.sync_tabs_region(context)?;

        // The pane of the active tab shows instead of the view, and so does
        // a cover of the selected file.
        if self.tab_shows() || self.shown_cover().is_some() {
            return self.show_attached(context);
        }

        self.show_selected_view(context)
    }

    /// Show the attached pane that shows, the active tab's or the pane of a
    /// provided view, in the view's place.
    fn show_attached(&mut self, context: &mut dyn Context) -> Result<()> {
        self.view_syntax.clear();
        self.show_pane(context, ViewPane::Attached)?;
        if self.search_target(context).is_some() {
            self.refresh_view_search(context)?;
        } else {
            self.hold_search(context)?;
        }
        self.wake_host();
        // A spanning view goes to the entry that the listing selects.
        self.follow_span(context)
    }

    /// Publish listing changes without replacing an unchanged file reader.
    pub(crate) fn show_listings(&mut self, context: &mut dyn Context) -> Result<()> {
        let nodes = self.nodes()?;
        self.sync_find(context, false)?;
        self.show_parent(context)?;
        if self.find.is_none() {
            self.show_current(context)?;
        }
        // The find pane repeats the current listing's headings below its
        // field, so the two views name the same columns.
        self.sync_find_headings(context)?;
        context.set_hidden(nodes.find_headings, !self.view.columns.any())?;

        Ok(())
    }

    /// Reload only the view, leaving the listing alone.
    ///
    /// A view that the host provides shows its pane without a read of the
    /// entry. Otherwise the read decides the views, as a partial Markdown
    /// file has no pretty view.
    pub(crate) fn show_selected_view(&mut self, context: &mut dyn Context) -> Result<()> {
        self.awaiting_viewport = false;
        let selected = self.selected_entry().cloned();
        self.view_subject = Subject::guess(selected.as_ref(), &self.previews);
        self.choose_view();
        if self.shows_provided() {
            return self.show_attached(context);
        }
        let (pane, view) = self.show_view(context, selected.as_ref())?;
        if pane == ViewPane::Attached {
            return self.show_attached(context);
        }
        self.finish_selected_view(context, selected.as_ref(), pane, &view)
    }

    /// Publish an already loaded directory without reading its entries again.
    pub(crate) fn show_directory_view(
        &mut self,
        context: &mut dyn Context,
        listing: Listing,
    ) -> Result<()> {
        let node = self.nodes()?.listing;
        let offset = context.view_of(node).unwrap_or_default().scroll;
        let selected = self.selected_entry().cloned();
        self.watch_view(context, selected.as_ref())?;
        self.directory_watch
            .track_view(selected.as_ref().map(|entry| entry.path.as_path()));
        let (pane, view) = self.publish_directory_view(context, listing, EMPTY_PLACEHOLDER)?;
        self.view_counts = view.counts;
        self.show_pane(context, pane)?;
        self.finish_selected_view(context, selected.as_ref(), pane, &view)?;
        context.scroll_node(node, ScrollOp::To(offset))?;
        Ok(())
    }

    /// Complete a view switch, retaining the held search and waking the
    /// host.
    pub(crate) fn finish_selected_view(
        &mut self,
        context: &mut dyn Context,
        selected: Option<&Entry>,
        pane: ViewPane,
        view: &ViewContent,
    ) -> Result<()> {
        let nodes = self.nodes()?;
        self.view_notice.clone_from(&view.notice);
        if let Some(text) = &view.markdown {
            self.images.clear_shown_markdown();
            self.view_syntax = "Markdown".into();
            let wrap = self.source_wrap;
            let numbers = self.line_numbers;
            let keep = self.search.keep(pane);
            // The reader shows a document rendered: its text is the raw view,
            // which the text pane shows.
            let epoch =
                context.with_widget_mut(nodes.markdown, |reader: &mut Markdown, context| {
                    let text = DocumentInput::Complete(text.clone());
                    let epoch = reader.replace(context, text, keep)?;
                    reader.set_source_options(context, wrap, numbers)?;
                    reader.set_view_type(context, ViewType::Rendered)?;
                    Ok(epoch)
                })?;
            self.markdown_document = selected.map(|entry| (epoch, entry.path.clone()));
            self.links.notes = selected
                .zip(self.notes_roots.as_ref())
                .and_then(|(entry, roots)| roots(&entry.path));
            self.links.asked = false;
            self.run_search(context)?;
            self.wake_host();
            return Ok(());
        }
        if pane == ViewPane::Markdown {
            self.run_search(context)?;
            self.wake_host();
            return Ok(());
        }
        if let Some(table) = &view.table {
            self.view_syntax.clear();
            context.with_widget_mut(nodes.table, |reader: &mut TableReader, context| {
                reader.set_data(table.clone());
                context.scroll(ScrollOp::To(Point { x: 0, y: 0 }));
                Ok(())
            })?;
            self.run_search(context)?;
            self.wake_host();
            return Ok(());
        }
        let text = view.lines.join("\n");

        // Only real file text gets a syntax. Preparing the highlighter here
        // settles that syntax, which a shebang can still decide. Text with no
        // syntax of its own is left unhighlighted.
        let highlighter = selected
            .filter(|_| view.is_source)
            .map(|entry| {
                let highlighter = SyntectHighlighter::for_path(&entry.path);
                highlighter.prepare(&text);
                highlighter
            })
            .filter(|highlighter| highlighter.syntax_name() != PLAIN_TEXT);
        self.view_syntax = highlighter
            .as_ref()
            .map_or_default(SyntectHighlighter::syntax_name);

        context.with_widget_mut(nodes.view, |view: &mut Editor, context| {
            view.set_highlighter(
                highlighter.map(|highlighter| Box::new(highlighter) as Box<dyn Highlighter>),
            );
            view.set_text(text);
            context.scroll(ScrollOp::To(Point { x: 0, y: 0 }));
            Ok(())
        })?;
        // The query outlives the text: a switch re-runs it over the new
        // view, and only a cancel drops it. In content-find mode the
        // query is the ripgrep pattern, so one matcher serves both.
        if pane == ViewPane::Text {
            self.run_search(context)?;
        } else {
            self.hold_search(context)?;
        }
        self.wake_host();
        Ok(())
    }

    /// Show the parent listing and its selection in the parent column.
    pub(crate) fn show_parent(&self, context: &mut dyn Context) -> Result<()> {
        let placeholder = if self.parent_place().is_none() {
            ROOT_PLACEHOLDER
        } else {
            EMPTY_PLACEHOLDER
        };
        context.with_widget_mut(
            self.nodes()?.parent,
            |column: &mut ListingColumn, context| {
                column.show(
                    context,
                    &self.parent,
                    self.parent.generation(),
                    self.parent_selected,
                    placeholder,
                );
                Ok(())
            },
        )
    }

    /// Show the current listing and its selection in the current column.
    pub(crate) fn show_current(&self, context: &mut dyn Context) -> Result<()> {
        let placeholder = if self.find.is_some() {
            find::EMPTY_RESULTS
        } else if self.view.changes_only {
            NO_CHANGES_PLACEHOLDER
        } else {
            EMPTY_PLACEHOLDER
        };
        let status = self.flat_notice();
        context.with_widget_mut(
            self.nodes()?.current,
            |column: &mut ListingColumn, context| {
                column.set_status(status);
                column.show(
                    context,
                    &self.directory,
                    self.directory.generation(),
                    self.selected,
                    placeholder,
                );
                Ok(())
            },
        )
    }

    /// Choose and show the view pane for `selected`.
    ///
    /// An image or a directory takes over the view area, and with nothing
    /// selected the view repeats the current listing's placeholder.
    /// A Markdown file shows in the reader, a table in the table reader,
    /// and anything else as text. An image loads off the key handler, and
    /// one that cannot load becomes a message once the loader says so.
    pub(crate) fn show_view(
        &mut self,
        context: &mut dyn Context,
        selected: Option<&Entry>,
    ) -> Result<(ViewPane, ViewContent)> {
        let same_file = selected.is_some_and(|entry| {
            self.view_watch.as_ref().map(|w| w.path.as_path()) == Some(entry.path.as_path())
        });
        if self.fixed_file.is_none() {
            self.watch_view(context, selected)?;
            self.directory_watch.track_view(
                selected
                    .filter(|entry| entry.leads_to_directory())
                    .map(|entry| entry.path.as_path()),
            );
        }
        let resolved_preview = selected.and_then(|entry| self.previews.resolve(&entry.path));
        let image =
            resolved_preview.is_none() && selected.is_some_and(|entry| viewable_image(&entry.path));
        let drawing = image && selected.is_some_and(|entry| is_svg_path(&entry.path));
        let virtual_text = self
            .view
            .change_text
            .as_ref()
            .filter(|_| self.selected_row().is_some_and(Entry::is_virtual));
        let loaded = match (selected, virtual_text) {
            (_, Some((_, text))) => Some(EntryView::Text(ViewContent::plain(
                text.split('\n')
                    .map(|line| entry::sanitize_line(line.strip_suffix('\r').unwrap_or(line)))
                    .collect(),
            ))),
            (Some(_), None) if image || resolved_preview.is_some() => None,
            (Some(entry), None) => Some(view_entry(entry, self.view.options())),
            (None, None) => Some(EntryView::Listing(Listing::default())),
        };
        let subject = match (selected, &loaded) {
            (None, Some(EntryView::Text(_))) => Subject::VirtualText,
            (None, _) => Subject::Nothing,
            (Some(_), Some(EntryView::Listing(_))) => Subject::Directory,
            (Some(_), _) if drawing => Subject::Drawing,
            (Some(_), _) if image => Subject::Image,
            (Some(_), _) if let Some(resolved) = &resolved_preview => {
                Subject::Preview(resolved.meta)
            }
            (Some(_), Some(EntryView::Text(view))) if view.markdown.is_some() => Subject::Markdown,
            (Some(_), Some(EntryView::Text(view))) if view.table.is_some() => Subject::Table,
            (Some(_), _) => Subject::File,
        };
        self.view_subject = subject;
        self.choose_view();
        if self.shows_provided() {
            return Ok((ViewPane::Attached, ViewContent::plain(Vec::new())));
        }
        // Drawings and registered previews with `has_raw` fall back to
        // `view_entry` (text or binary inspection) when the user picks `raw`.
        let raw_override = self.view_shown == Some(View::Raw)
            && (drawing || resolved_preview.as_ref().is_some_and(|r| r.meta.has_raw));
        let loaded = match selected {
            Some(entry) if raw_override => Some(view_entry(entry, self.view.options())),
            _ => loaded,
        };
        let (pane, view) = match loaded {
            None => {
                self.request_async_view(context, selected, resolved_preview.as_ref(), same_file)?
            }
            Some(EntryView::Text(view)) => {
                self.cancel_image();
                self.view_preview_label = None;
                let view = if self.view_shown == Some(View::Raw) {
                    view.into_raw()
                } else {
                    view
                };
                let pane = if view.markdown.is_some() {
                    ViewPane::Markdown
                } else if view.table.is_some() {
                    ViewPane::Table
                } else {
                    ViewPane::Text
                };
                (pane, view)
            }
            Some(EntryView::Listing(listing)) => {
                // With nothing selected, the view repeats the listing's
                // placeholder.
                let placeholder = match (selected, self.find.is_some()) {
                    (None, true) => "",
                    (None, false) if self.view.changes_only => NO_CHANGES_PLACEHOLDER,
                    _ => EMPTY_PLACEHOLDER,
                };
                self.publish_directory_view(context, listing, placeholder)?
            }
        };
        self.view_counts = view.counts;
        self.show_pane(context, pane)?;
        Ok((pane, view))
    }

    /// Dispatch an asynchronous built-in image or registered preview request.
    fn request_async_view(
        &mut self,
        context: &mut dyn Context,
        selected: Option<&Entry>,
        resolved: Option<&crate::preview::ResolvedPreview>,
        same_file: bool,
    ) -> Result<(ViewPane, ViewContent)> {
        if let Some(resolved) = resolved {
            let target_pane = pane_for_kind(resolved.meta.kind);
            if let Some(entry) = selected {
                let page = if resolved.meta.kind == PreviewKind::Paged
                    && self.view_pane == ViewPane::Paged
                    && same_file
                {
                    context
                        .with_widget(self.nodes()?.paged, |p: &PagedImagePane| Ok(p.page()))
                        .unwrap_or(0)
                } else {
                    0
                };
                let mut params =
                    PreviewParams::for_kind(resolved.meta.kind, page, self.video_frames);
                if resolved.meta.kind == PreviewKind::Strip {
                    let nodes = self.nodes()?;
                    let size = context
                        .view_of(nodes.region)
                        .map(|view| view.content_size())
                        .filter(|s| s.w > 0 && s.h > 0);
                    let media_path = Some(entry.path.clone());
                    let media_player = self.previews.media_player();
                    // Another video that plays goes on as this one. One that
                    // is paused or has ended gives way to the contact sheet.
                    let (leaves, plays) = context
                        .with_widget(nodes.strip, |pane: &FilmstripPane| {
                            let open = pane.active_media_path(context);
                            let status = pane.playback_status(context);
                            Ok((
                                open.is_some_and(|open| open != entry.path),
                                status.is_some_and(|status| status.playing),
                            ))
                        })
                        .unwrap_or_default();
                    if leaves
                        && plays
                        && let Some(player) = media_player.as_ref()
                    {
                        let take_focus = self.view_keeps_keys(context);
                        context.with_widget_mut(nodes.strip, |pane: &mut FilmstripPane, ctx| {
                            pane.switch_playback(ctx, &entry.path, player, take_focus)?;
                            Ok(())
                        })?;
                    } else {
                        let keys = context.keeps_focus(nodes.strip);
                        context.with_widget_mut(nodes.strip, |pane: &mut FilmstripPane, ctx| {
                            if leaves {
                                pane.stop_playback(ctx, false)?;
                                pane.clear_frames(ctx)?;
                            }
                            pane.set_media_source(media_path, media_player);
                            Ok(())
                        })?;
                        if leaves && keys {
                            context.focus_when_admitted(nodes.strip)?;
                        }
                    }
                    // The media source is ready for a direct transition even
                    // before the host has laid out the new viewer.
                    if self.fixed_file.is_some() && size.is_none() {
                        context.observe_layout(nodes.region)?;
                        self.awaiting_viewport = true;
                        return Ok((target_pane, ViewContent::plain(Vec::new())));
                    }
                    let size = size.unwrap_or(canopy::geom::Size::new(80, 24));
                    params = params.with_viewport(
                        size.w.max(20),
                        size.h.max(10),
                        context.graphics().cell_aspect(),
                    );
                }
                self.request_preview(context, &entry.path, resolved, params)?;
            }
            return Ok((target_pane, ViewContent::plain(Vec::new())));
        }
        if let Some(entry) = selected {
            self.request_image(context, &entry.path)?;
        }
        Ok((ViewPane::Image, ViewContent::plain(Vec::new())))
    }

    /// Show a directory snapshot, then retain it for watcher comparisons.
    fn publish_directory_view(
        &mut self,
        context: &mut dyn Context,
        listing: Listing,
        placeholder: &'static str,
    ) -> Result<(ViewPane, ViewContent)> {
        // A view selects nothing, so no row is highlighted.
        let node = self.nodes()?.listing;
        self.view_listing.replace(Some(listing));
        let shown = &self.view_listing;
        context.with_widget_mut(node, |column: &mut ListingColumn, context| {
            if let Some(listing) = shown.as_ref() {
                column.show(context, listing, shown.generation(), None, placeholder);
            }
            Ok(())
        })?;
        Ok((ViewPane::Listing, ViewContent::plain(Vec::new())))
    }

    /// Show `pane` as the row's last pane and hide the other views, and
    /// every attached pane but the one `pane` names. A pane other than the
    /// image pane drops an image that has not loaded yet.
    pub(crate) fn show_pane(&mut self, context: &mut dyn Context, pane: ViewPane) -> Result<()> {
        let keeps_async = matches!(
            pane,
            ViewPane::Image | ViewPane::Animated | ViewPane::Paged | ViewPane::Strip
        ) || (pane == ViewPane::Markdown && self.view_preview_label.is_some());
        if !keeps_async {
            self.cancel_image();
            self.view_preview_label = None;
        }
        // A Markdown inspector lies inside the reader and holds a modal, so a
        // pane that replaces the reader closes it. The modal closes once this
        // dispatch ends, and the focus target takes the keys then, if the view
        // gets them back.
        if self.view_pane == ViewPane::Markdown && pane != ViewPane::Markdown {
            context.with_widget_mut(self.nodes()?.markdown, |reader: &mut Markdown, context| {
                reader.dismiss_inspector(context)
            })?;
        }
        if self.view_pane == ViewPane::Strip && pane != ViewPane::Strip {
            context.with_widget_mut(self.nodes()?.strip, |strip: &mut FilmstripPane, ctx| {
                strip.stop_playback(ctx, false)?;
                Ok(())
            })?;
        }
        let transfer_focus =
            self.view_keeps_keys(context) && !context.keeps_focus(self.nodes()?.search_field);
        self.view_pane = pane;
        self.view_notice = None;
        if pane != ViewPane::Listing {
            self.view_listing.replace(None);
        }
        // A hidden reader is not served. A note that shows again loads again.
        if pane != ViewPane::Markdown {
            self.markdown_document = None;
        }
        if pane == ViewPane::Attached {
            self.view_watch = None;
            self.view_counts = None;
        }
        let nodes = self.nodes()?;
        for (node, shows) in [
            (nodes.view_frame, ViewPane::Text),
            (nodes.markdown_frame, ViewPane::Markdown),
            (nodes.table_frame, ViewPane::Table),
            (nodes.listing, ViewPane::Listing),
            (nodes.image_frame, ViewPane::Image),
            (nodes.animated_frame, ViewPane::Animated),
            (nodes.paged_frame, ViewPane::Paged),
            (nodes.strip_frame, ViewPane::Strip),
            (nodes.attached, ViewPane::Attached),
        ] {
            context.set_hidden(node, pane != shows)?;
        }
        context.with_widget_mut(nodes.animated, |anim: &mut AnimatedImagePane, ctx| {
            anim.set_visible(ctx, pane == ViewPane::Animated)
        })?;
        let shown = self.current_pane().filter(|_| pane == ViewPane::Attached);
        for node in self.view_panes().map(|pane| pane.node) {
            context.set_hidden(node, Some(node) != shown)?;
        }
        self.rest_spans(shown);
        self.sync_attached_centered(context)?;
        self.sync_tab_bar(context)?;
        // The region takes focus only while it is the focus target. Over a
        // pane that takes the keys, focus repair and a closing modal pass
        // focus on to that pane.
        let focusable = self.key_pane().is_none();
        context.update(nodes.region, |region: &mut Container| {
            region.set_focusable(focusable);
        })?;
        // Focus inside a pane that takes the keys, such as in the Markdown
        // reader's inspector, stays there. The region takes focus back from
        // a pane that no longer shows.
        let target = self.focus_target()?;
        let inside = target != nodes.region && context.keeps_focus(target);
        if transfer_focus && !inside {
            context.focus_when_admitted(target)?;
        }
        Ok(())
    }

    /// Show the tabs above the view, or hide the bar while no persistent tab
    /// is open, or while they show in a region of their own.
    pub(crate) fn sync_tab_bar(&self, context: &mut dyn Context) -> Result<()> {
        let tabs = if self.split_shown_now() {
            Vec::new()
        } else {
            self.bar_tabs()
        };
        let active = self.active_tab();
        let bar = self.nodes()?.tab_bar;
        context.set_hidden(bar, tabs.is_empty())?;
        context.update(bar, |bar: &mut TabBar| {
            bar.set_tabs_with_icons(tabs, active);
        })?;
        self.sync_frame_labels(context)
    }

    /// Return the view pane that shows and scrolls: the text view, the
    /// Markdown reader, the table, the directory view, or the attached pane.
    /// An image pans instead, so it has none.
    pub(crate) fn scrolling_view(&self, nodes: &Nodes) -> Option<NodeId> {
        match self.view_pane {
            ViewPane::Text => Some(nodes.view),
            ViewPane::Markdown => Some(nodes.markdown),
            ViewPane::Table => Some(nodes.table),
            ViewPane::Listing => Some(nodes.listing),
            ViewPane::Strip => Some(nodes.strip),
            ViewPane::Attached => self.current_pane(),
            ViewPane::Image | ViewPane::Animated | ViewPane::Paged => None,
        }
    }

    /// Apply `op` to the view pane that shows. An image ignores it; a paged
    /// document turns pages.
    pub(crate) fn scroll_view_content(
        &mut self,
        context: &mut dyn Context,
        op: ScrollOp,
    ) -> Result<()> {
        if self.view_pane == ViewPane::Paged {
            return self.scroll_paged_view(context, op);
        }
        if self.view_pane == ViewPane::Strip
            && context.with_widget_mut(self.nodes()?.strip, |pane: &mut FilmstripPane, ctx| {
                pane.scroll_inspect(ctx, op)
            })?
        {
            return Ok(());
        }
        if self.view_pane == ViewPane::Attached
            && let Some(node) = self.current_pane()
        {
            scroll_attached(context, node, op)?;
            self.wake_host();
            return self.follow_span(context);
        }
        if self.view_pane == ViewPane::Markdown {
            return context
                .with_widget_mut(self.nodes()?.markdown, |reader: &mut Markdown, context| {
                    reader.scroll_view(context, op)
                });
        }
        // A table pages by the rows beneath its pinned header, and a page,
        // the top, and the bottom move a selected cell with the rows.
        if self.view_pane == ViewPane::Table {
            let (nav, count) = match op {
                ScrollOp::Pages(ScrollDirection::Up, count) => (Some(NavIntent::PageUp), count),
                ScrollOp::Pages(_, count) => (Some(NavIntent::PageDown), count),
                ScrollOp::To(Point { y: 0, .. }) | ScrollOp::Top => (Some(NavIntent::First), 1),
                ScrollOp::To(Point { y: u32::MAX, .. }) | ScrollOp::Bottom => {
                    (Some(NavIntent::Last), 1)
                }
                _ => (None, 0),
            };
            return context.with_widget_mut(
                self.nodes()?.table,
                |reader: &mut TableReader, context| {
                    match nav {
                        Some(nav) => {
                            for _ in 0..count {
                                reader.navigate(context, nav);
                            }
                        }
                        None => {
                            reader.scroll(context, op);
                        }
                    }
                    Ok(())
                },
            );
        }
        if let Some(node) = self.scrolling_view(&self.nodes()?) {
            context.scroll_node(node, op)?;
        }
        // The selection follows a spanning pane in the turn of the scroll.
        self.follow_span(context)
    }

    /// Show the views as centered mode says.
    ///
    /// The listing and the readers center their own content: the view's
    /// reader, and each reader the browser serves for a host, such as an
    /// audio editor's. Each frame centers the natural width of the view it
    /// holds, and a view without one fills its frame.
    pub(crate) fn sync_centered(&self, context: &mut dyn Context) -> Result<()> {
        let nodes = self.nodes()?;
        let centered = self.centered;
        context.update(nodes.listing, |column: &mut ListingColumn| {
            column.set_centered(centered);
        })?;
        let readers =
            iter::once(nodes.markdown).chain(self.hosted_readers.iter().map(|hosted| hosted.node));
        for reader in readers {
            context.with_widget_mut(reader, |reader: &mut Markdown, context| {
                reader.set_centered(context, centered)
            })?;
        }
        for frame in [
            nodes.view_frame,
            nodes.markdown_frame,
            nodes.image_frame,
            nodes.animated_frame,
            nodes.paged_frame,
            nodes.strip_frame,
        ] {
            context.set_layout_override(frame, LayoutOverride::new().center_natural(centered))?;
        }
        self.sync_attached_centered(context)
    }

    /// Center what the attached frame shows as centered mode says: a
    /// provided view centers as the view it stands in for does. A tab and a
    /// cover fill the frame, since each is a tool of its own, such as a
    /// terminal or an audio editor, which lays out its own content.
    fn sync_attached_centered(&self, context: &mut dyn Context) -> Result<()> {
        let centers = self.centered && !self.tab_shows() && self.shown_cover().is_none();
        context.set_layout_override(
            self.nodes()?.attached,
            LayoutOverride::new().center_natural(centers),
        )
    }

    /// Return the text view's editor configuration.
    pub(crate) fn view_config(&self) -> EditorConfig {
        EditorConfig::new()
            .with_interaction(Interaction::Display)
            .with_wrap(self.source_wrap)
            .with_line_numbers(self.line_numbers)
    }

    /// Return the path the header shows: the viewed entry while the view
    /// shows alone, and the current directory otherwise, each as the user
    /// walked to it. With it come the component counts up to each crossed
    /// link, which the header marks.
    pub(crate) fn header_path(&self) -> (PathBuf, Vec<usize>) {
        let (directory, links) = trail::logical_parts(self.effective_trail(), &self.current_dir);
        match self.selected_entry() {
            Some(entry) if self.view_only() => match entry.path.strip_prefix(&self.current_dir) {
                Ok(below) => (directory.join(below), links),
                Err(_) => (entry.path.clone(), Vec::new()),
            },
            _ => (directory, links),
        }
    }

    /// Stop a table's cell selection, end what the focused reader has
    /// open, refit a focused zoomed image, leave find or jump, or clear the
    /// view search. One call ends one of these.
    /// Return false when the host can give focus back to the listing.
    pub fn cancel_view(&mut self, context: &mut dyn Context) -> Result<bool> {
        // A table that selects a cell stops, and nothing else ends.
        if self.view_has_keys(context) && self.table_selects(context)? {
            context.with_widget_mut(self.nodes()?.table, |reader: &mut TableReader, context| {
                reader.leave_interact(context);
                Ok(())
            })?;
            return Ok(true);
        }
        // A reader that ends a selection, a cursor, or a block edit ends
        // nothing else.
        if self.view_pane == ViewPane::Markdown
            && self.view_has_keys(context)
            && context
                .with_widget_mut(self.nodes()?.markdown, |reader: &mut Markdown, context| {
                    reader.escape(context)
                })?
        {
            return Ok(true);
        }
        if self.view_has_keys(context) && self.view_image_zoomed(context) {
            match self.view_pane {
                ViewPane::Image => context
                    .with_widget_mut(self.nodes()?.image, |image: &mut ImageView, ctx| {
                        image.fit(ctx)
                    }),
                ViewPane::Animated => context.with_widget_mut(
                    self.nodes()?.animated,
                    |pane: &mut AnimatedImagePane, ctx| pane.fit(ctx),
                ),
                ViewPane::Paged => context
                    .with_widget_mut(self.nodes()?.paged, |pane: &mut PagedImagePane, ctx| {
                        pane.fit(ctx)
                    }),
                ViewPane::Strip => context
                    .with_widget_mut(self.nodes()?.strip, |pane: &mut FilmstripPane, ctx| {
                        pane.fit(ctx)
                    }),
                _ => Ok(()),
            }?;
            return Ok(true);
        }
        if self.view_has_keys(context)
            && self.view_pane == ViewPane::Strip
            && context.with_widget_mut(self.nodes()?.strip, |pane: &mut FilmstripPane, ctx| {
                if pane.stop_playback(ctx, true)? {
                    return Ok(true);
                }
                pane.leave_inspect(ctx)
            })?
        {
            return Ok(true);
        }
        if let Some(node) = self.keyed_tab_pane(context).or_else(|| {
            (self.view_pane == ViewPane::Attached && self.view_has_keys(context))
                .then(|| self.current_pane())
                .flatten()
        }) && cancel_attached(context, node)?
        {
            return Ok(true);
        }
        if self.find.is_some() {
            self.close_find(context)?;
            return Ok(true);
        }
        if !self.search.is_empty() || (self.fixed_file.is_some() && self.search.is_open()) {
            self.clear_search(context)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Move one step within the view, or in split mode within the tab while
    /// the tabs column has the keys. Text, directories, and an attached
    /// pane scroll a line up or down, and [`scroll_step`] columns sideways.
    /// An image pans. The reader and a table take the step as their own
    /// intent, and a table steps through its columns sideways.
    pub(crate) fn pan_view_by(
        &mut self,
        context: &mut dyn Context,
        dir: ScrollDirection,
    ) -> Result<()> {
        if let Some(node) = self.keyed_tab_pane(context) {
            pan_attached(context, node, dir)?;
            self.wake_host();
            return Ok(());
        }
        match self.view_pane {
            ViewPane::Image => {
                return context
                    .with_widget_mut(self.nodes()?.image, |image: &mut ImageView, context| {
                        image.pan(context, dir)
                    });
            }
            ViewPane::Animated => {
                return context.with_widget_mut(
                    self.nodes()?.animated,
                    |pane: &mut AnimatedImagePane, ctx| pane.pan(ctx, dir),
                );
            }
            ViewPane::Paged => {
                let zoomed = context
                    .with_widget(self.nodes()?.paged, |pane: &PagedImagePane| {
                        Ok(pane.is_zoomed(context))
                    })?;
                if zoomed {
                    return context
                        .with_widget_mut(self.nodes()?.paged, |pane: &mut PagedImagePane, ctx| {
                            pane.pan(ctx, dir)
                        });
                }
                return match dir {
                    ScrollDirection::Down => self.step_paged_view(context, 1),
                    ScrollDirection::Up => self.step_paged_view(context, -1),
                    ScrollDirection::Left | ScrollDirection::Right => Ok(()),
                };
            }
            ViewPane::Strip => {
                if context
                    .with_widget_mut(self.nodes()?.strip, |pane: &mut FilmstripPane, ctx| {
                        pane.pan_inspect(ctx, dir)
                    })?
                {
                    return Ok(());
                }
            }
            ViewPane::Attached => {
                if let Some(node) = self.current_pane() {
                    pan_attached(context, node, dir)?;
                    self.wake_host();
                }
                return self.follow_span(context);
            }
            // The reader and a table move by their own intents: a table
            // steps through its columns sideways.
            ViewPane::Markdown | ViewPane::Table => {
                let intent = match dir {
                    ScrollDirection::Up => NavIntent::Up,
                    ScrollDirection::Down => NavIntent::Down,
                    ScrollDirection::Left => NavIntent::Left,
                    ScrollDirection::Right => NavIntent::Right,
                };
                let Some(node) = self.scrolling_view(&self.nodes()?) else {
                    return Ok(());
                };
                return context.with_widget_dyn_mut(node, |widget, context| {
                    widget.on_intent(intent.into(), context)
                });
            }
            ViewPane::Text | ViewPane::Listing => {}
        }
        match dir {
            ScrollDirection::Up => self.scroll_view(context, -1),
            ScrollDirection::Down => self.scroll_view(context, 1),
            _ if self.source_wrap == WrapMode::None => {
                let Some(node) = self.scrolling_view(&self.nodes()?) else {
                    return Ok(());
                };
                let step = scroll_step(context, node, dir);
                context
                    .scroll_node(node, ScrollOp::Lines(dir, step))
                    .map(drop)
            }
            _ => Ok(()),
        }
    }

    /// Apply `op` to the pane that the view's keys move: in split mode, the
    /// tab while the tabs column has the keys, and otherwise the view pane
    /// that shows.
    pub(crate) fn scroll_keyed(&mut self, context: &mut dyn Context, op: ScrollOp) -> Result<()> {
        match self.keyed_tab_pane(context) {
            Some(node) => {
                scroll_attached(context, node, op)?;
                self.wake_host();
                Ok(())
            }
            None => self.scroll_view_content(context, op),
        }
    }

    /// Request a specific zero-based page of the currently selected paged
    /// document (clamped by the handler if past the end).
    pub(crate) fn request_paged_page(
        &mut self,
        context: &mut dyn Context,
        page: usize,
    ) -> Result<()> {
        if self.view_pane != ViewPane::Paged {
            return Ok(());
        }
        let Some(entry) = self.selected_entry().cloned() else {
            return Ok(());
        };
        let Some(resolved) = self.previews.resolve(&entry.path) else {
            return Ok(());
        };
        if resolved.meta.kind != PreviewKind::Paged {
            return Ok(());
        }
        let target =
            context.with_widget_mut(self.nodes()?.paged, |pane: &mut PagedImagePane, _| {
                if pane.page_count() > 0 {
                    let clamped = page.min(pane.page_count() - 1);
                    pane.set_target_page(clamped);
                    Ok(clamped)
                } else {
                    pane.set_target_page(page);
                    Ok(page)
                }
            })?;
        let params = PreviewParams::for_kind(PreviewKind::Paged, target, self.video_frames);
        self.request_preview(context, &entry.path, &resolved, params)
    }

    /// Step the paged document view by `delta` pages.
    pub(crate) fn step_paged_view(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        if let Some(node) = self.keyed_media_attached(context) {
            if let Ok(paged) = context.typed_id::<PagedImagePane>(node) {
                context.update(paged, |pane: &mut PagedImagePane| {
                    pane.step_page(delta);
                })?;
                self.wake_host();
            } else if let Ok(strip) = context.typed_id::<FilmstripPane>(node) {
                context.with_widget_mut(strip, |pane: &mut FilmstripPane, ctx| {
                    pane.step_inspect(ctx, delta)?;
                    Ok(())
                })?;
            }
            return Ok(());
        }
        if self.view_pane == ViewPane::Strip {
            context.with_widget_mut(self.nodes()?.strip, |pane: &mut FilmstripPane, ctx| {
                pane.step_inspect(ctx, delta)?;
                Ok(())
            })?;
            return Ok(());
        }
        if self.view_pane != ViewPane::Paged {
            return Ok(());
        }
        let target =
            context.with_widget_mut(self.nodes()?.paged, |pane: &mut PagedImagePane, _| {
                let next = pane.step_page(delta);
                pane.take_pending_page();
                Ok(next)
            })?;
        if let Some(page) = target {
            self.request_paged_page(context, page)?;
        }
        Ok(())
    }

    /// Jump to the last page of the currently selected paged document.
    fn request_paged_last_page(&mut self, context: &mut dyn Context) -> Result<()> {
        let last = context.with_widget(self.nodes()?.paged, |pane: &PagedImagePane| {
            Ok(pane.page_count().saturating_sub(1))
        })?;
        self.request_paged_page(context, last)
    }

    /// Handle a scroll operation on [`ViewPane::Paged`].
    fn scroll_paged_view(&mut self, context: &mut dyn Context, op: ScrollOp) -> Result<()> {
        match op {
            ScrollOp::Pages(ScrollDirection::Up, count) => {
                self.step_paged_view(context, -i32::try_from(count).unwrap_or(i32::MAX))
            }
            ScrollOp::Pages(_, count) => {
                self.step_paged_view(context, i32::try_from(count).unwrap_or(i32::MAX))
            }
            ScrollOp::To(Point { y: 0, .. }) | ScrollOp::Top => self.request_paged_page(context, 0),
            ScrollOp::To(Point { y: u32::MAX, .. }) | ScrollOp::Bottom => {
                self.request_paged_last_page(context)
            }
            ScrollOp::By(_, dy) if dy != 0 => {
                let dir = if dy > 0 {
                    ScrollDirection::Down
                } else {
                    ScrollDirection::Up
                };
                self.pan_view_by(context, dir)
            }
            ScrollOp::Lines(dir, _) => self.pan_view_by(context, dir),
            _ => Ok(()),
        }
    }

    /// Return the pane of the tabs column while it has the keys, which the
    /// view's keys then move in place of the view.
    fn keyed_tab_pane(&self, context: &dyn ViewContext) -> Option<NodeId> {
        self.tabs_pane()
            .map(|pane| pane.node)
            .filter(|_| self.tabs_have_keys(context))
    }

    /// Apply host presentation controls without replacing document state.
    pub(crate) fn apply_source_options(&self, context: &mut dyn Context) -> Result<()> {
        let nodes = self.nodes()?;
        let config = self.view_config();
        context.update(nodes.view, |view: &mut Editor| view.set_config(config))?;
        context.with_widget_mut(nodes.markdown, |reader: &mut Markdown, context| {
            reader.set_source_options(context, self.source_wrap, self.line_numbers)
        })
    }

    /// Return the active media pane node (keyed tab pane or view pane) and
    /// focus target to return to when video playback stops.
    fn active_media_return_focus(&self, context: &dyn ViewContext) -> Option<NodeId> {
        if self.tabs_have_keys(context) {
            self.tabs_focus_target().ok()
        } else {
            self.focus_target().ok()
        }
    }

    /// Return the attached tab pane that currently holds media controls, if
    /// any.
    fn keyed_media_attached(&self, context: &dyn ViewContext) -> Option<NodeId> {
        self.keyed_tab_pane(context).or_else(|| {
            (self.view_pane == ViewPane::Attached)
                .then(|| self.current_pane())
                .flatten()
        })
    }

    /// Resolve the active media pane (`AnimatedImagePane` or `FilmstripPane`).
    ///
    /// When an attached tab pane holds focus (such as a pinned text tab in
    /// split mode), return `None` if it is not a media pane instead of falling
    /// through to an unfocused preview in the main view pane.
    fn active_media_pane(&self, context: &dyn ViewContext) -> Option<ActiveMediaPane> {
        if let Some(node) = self.keyed_media_attached(context) {
            if context.typed_id::<AnimatedImagePane>(node).is_ok() {
                return Some(ActiveMediaPane::Animated(node));
            }
            if context.typed_id::<FilmstripPane>(node).is_ok() {
                return Some(ActiveMediaPane::Strip(node));
            }
            return None;
        }
        let nodes = self.nodes().ok()?;
        match self.view_pane {
            ViewPane::Animated => Some(ActiveMediaPane::Animated(nodes.animated)),
            ViewPane::Strip => Some(ActiveMediaPane::Strip(nodes.strip)),
            _ => None,
        }
    }

    /// Stop video playback and show the contact sheet. Keep focus in
    /// another pane if the host moved it there.
    pub fn stop_playback(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Some(ActiveMediaPane::Strip(strip)) = self.active_media_pane(context) {
            let focused = context.is_on_focus_path(strip);
            context.with_widget_mut(strip, |pane: &mut FilmstripPane, ctx| {
                pane.stop_playback(ctx, focused)
            })?;
        }
        Ok(())
    }

    /// Start the video with the given settings from its first audio sample.
    pub fn start_playback_with_audio(
        &mut self,
        context: &mut dyn Context,
        audio: PlaybackAudio,
    ) -> Result<()> {
        let ret = self.active_media_return_focus(context);
        if let Some(ActiveMediaPane::Strip(strip)) = self.active_media_pane(context) {
            context.with_widget_mut(strip, |pane: &mut FilmstripPane, ctx| {
                let take_focus = self.fixed_file.is_none() || ctx.is_on_focus_path(strip);
                pane.open_player(ctx, ret, take_focus, audio)
            })?;
        }
        Ok(())
    }

    /// Toggle play/pause on the active animated image or video player (or start
    /// video playback when on a video contact sheet).
    pub(crate) fn toggle_media_playback(&mut self, context: &mut dyn Context) -> Result<bool> {
        let ret = self.active_media_return_focus(context);
        match self.active_media_pane(context) {
            Some(ActiveMediaPane::Animated(anim)) => {
                context.with_widget_mut(anim, |pane: &mut AnimatedImagePane, ctx| {
                    pane.toggle_play(ctx)
                })?;
                Ok(true)
            }
            Some(ActiveMediaPane::Strip(strip)) => context
                .with_widget_mut(strip, |pane: &mut FilmstripPane, ctx| {
                    pane.toggle_playback(ctx, ret)
                }),
            None => Ok(false),
        }
    }

    /// Step backward or forward by `delta` frames on an animated image.
    pub(crate) fn step_media_frame_by(
        &mut self,
        context: &mut dyn Context,
        delta: i32,
    ) -> Result<bool> {
        match self.active_media_pane(context) {
            Some(ActiveMediaPane::Animated(anim)) => {
                context.with_widget_mut(anim, |pane: &mut AnimatedImagePane, ctx| {
                    pane.step_frame(ctx, delta)
                })?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Seek active video playback relatively by `delta_secs`.
    pub(crate) fn seek_active_media(
        &mut self,
        context: &mut dyn Context,
        delta_secs: f64,
    ) -> Result<bool> {
        match self.active_media_pane(context) {
            Some(ActiveMediaPane::Strip(strip)) => context
                .with_widget_mut(strip, |pane: &mut FilmstripPane, ctx| {
                    pane.seek_media(ctx, delta_secs)
                }),
            _ => Ok(false),
        }
    }

    /// Toggle mute on active video playback.
    pub(crate) fn toggle_active_mute(&mut self, context: &mut dyn Context) -> Result<bool> {
        match self.active_media_pane(context) {
            Some(ActiveMediaPane::Strip(strip)) => context
                .with_widget_mut(strip, |pane: &mut FilmstripPane, ctx| pane.toggle_mute(ctx)),
            _ => Ok(false),
        }
    }

    /// Set absolute volume (`0.0..=1.0`) on active video playback.
    pub(crate) fn set_active_volume(
        &mut self,
        context: &mut dyn Context,
        volume: f32,
    ) -> Result<bool> {
        match self.active_media_pane(context) {
            Some(ActiveMediaPane::Strip(strip)) => context
                .with_widget_mut(strip, |pane: &mut FilmstripPane, ctx| {
                    pane.set_volume(ctx, volume)
                }),
            _ => Ok(false),
        }
    }

    /// Return whether an animated image or video in the active view/tab is
    /// currently playing.
    pub(crate) fn media_playing(&self, context: &dyn ViewContext) -> bool {
        match self.active_media_pane(context) {
            Some(ActiveMediaPane::Animated(anim)) => context
                .with_widget(anim, |pane: &AnimatedImagePane| Ok(pane.playing()))
                .unwrap_or(false),
            Some(ActiveMediaPane::Strip(strip)) => context
                .with_widget(strip, |pane: &FilmstripPane| Ok(pane.is_playing(context)))
                .unwrap_or(false),
            None => false,
        }
    }

    /// Return the current playback position in seconds, if a video is playing.
    pub(crate) fn media_playback_position(&self, context: &dyn ViewContext) -> Option<f64> {
        self.media_status(context)
            .map(|status| status.position_secs)
    }

    /// Read the live player's mute and volume, including for a silent clip.
    #[must_use]
    pub fn playback_audio(&self, context: &dyn ViewContext) -> Option<PlaybackAudio> {
        self.media_status(context).map(|status| status.audio())
    }

    /// Return the active player status in the view or a pinned tab.
    fn media_status(&self, context: &dyn ViewContext) -> Option<MediaStatus> {
        match self.active_media_pane(context) {
            Some(ActiveMediaPane::Strip(strip)) => context
                .with_widget(strip, |pane: &FilmstripPane| {
                    Ok(pane.playback_status(context))
                })
                .ok()
                .flatten(),
            _ => None,
        }
    }

    /// Return total decoded frames in the active animated image or video strip.
    pub(crate) fn media_frame_count(&self, context: &dyn ViewContext) -> Option<usize> {
        match self.active_media_pane(context) {
            Some(ActiveMediaPane::Animated(anim)) => context
                .with_widget(anim, |pane: &AnimatedImagePane| Ok(pane.frame_count()))
                .ok(),
            Some(ActiveMediaPane::Strip(strip)) => context
                .with_widget(strip, |pane: &FilmstripPane| Ok(pane.frame_count()))
                .ok(),
            None => None,
        }
    }

    /// Return the zero-based frame index of the active animated image or
    /// inspected strip frame.
    pub(crate) fn media_frame_index(&self, context: &dyn ViewContext) -> Option<usize> {
        match self.active_media_pane(context) {
            Some(ActiveMediaPane::Animated(anim)) => context
                .with_widget(anim, |pane: &AnimatedImagePane| Ok(pane.frame_index()))
                .ok(),
            Some(ActiveMediaPane::Strip(strip)) => context
                .with_widget(strip, |pane: &FilmstripPane| Ok(pane.inspect_index()))
                .ok()
                .flatten(),
            None => None,
        }
    }

    /// Return the scroll offset of the view pane that shows, for automation.
    pub(crate) fn active_view_offset(&self, context: &dyn Context) -> usize {
        if self.view_pane == ViewPane::Markdown {
            return self
                .nodes
                .and_then(|nodes| {
                    context
                        .with_widget(nodes.markdown, |reader: &Markdown| {
                            Ok(reader.view_offset(context))
                        })
                        .ok()
                })
                .unwrap_or(0) as usize;
        }
        self.nodes
            .and_then(|nodes| self.scrolling_view(&nodes))
            .and_then(|node| context.view_of(node))
            .map_or(0, |view| {
                usize::try_from(view.scroll.y).unwrap_or(usize::MAX)
            })
    }
}

/// Move the attached pane `node` one step: an image pans, a paged document
/// pans when zoomed or turns pages when fitted, a contact sheet inspects or
/// scrolls, and any other pane scrolls by [`scroll_step`].
fn pan_attached(context: &mut dyn Context, node: NodeId, dir: ScrollDirection) -> Result<()> {
    if let Ok(image) = context.typed_id::<ImageView>(node) {
        context.with_widget_mut(image, |image: &mut ImageView, context| {
            image.pan(context, dir)
        })
    } else if let Ok(anim) = context.typed_id::<AnimatedImagePane>(node) {
        context.with_widget_mut(anim, |pane: &mut AnimatedImagePane, ctx| pane.pan(ctx, dir))
    } else if let Ok(paged) = context.typed_id::<PagedImagePane>(node) {
        let zoomed =
            context.with_widget(paged, |pane: &PagedImagePane| Ok(pane.is_zoomed(context)))?;
        if zoomed {
            context.with_widget_mut(paged, |pane: &mut PagedImagePane, ctx| pane.pan(ctx, dir))
        } else {
            let delta = match dir {
                ScrollDirection::Down => 1,
                ScrollDirection::Up => -1,
                ScrollDirection::Left | ScrollDirection::Right => 0,
            };
            if delta != 0 {
                context.update(paged, |pane: &mut PagedImagePane| {
                    pane.step_page(delta);
                })?;
            }
            Ok(())
        }
    } else if let Ok(strip) = context.typed_id::<FilmstripPane>(node) {
        if context.with_widget_mut(strip, |pane: &mut FilmstripPane, ctx| {
            pane.pan_inspect(ctx, dir)
        })? {
            Ok(())
        } else {
            let step = scroll_step(context, node, dir);
            context
                .scroll_node(node, ScrollOp::Lines(dir, step))
                .map(drop)
        }
    } else {
        let step = scroll_step(context, node, dir);
        context
            .scroll_node(node, ScrollOp::Lines(dir, step))
            .map(drop)
    }
}

/// Apply `op` to an attached pane `node`, routing page jumps to paged visual
/// tabs and frame steps to inspected contact-sheet tabs.
fn scroll_attached(context: &mut dyn Context, node: NodeId, op: ScrollOp) -> Result<()> {
    if let Ok(paged) = context.typed_id::<PagedImagePane>(node) {
        match op {
            ScrollOp::Pages(ScrollDirection::Up, count) => {
                let delta = -i32::try_from(count).unwrap_or(i32::MAX);
                context.update(paged, |pane: &mut PagedImagePane| {
                    pane.step_page(delta);
                })?;
            }
            ScrollOp::Pages(_, count) => {
                let delta = i32::try_from(count).unwrap_or(i32::MAX);
                context.update(paged, |pane: &mut PagedImagePane| {
                    pane.step_page(delta);
                })?;
            }
            ScrollOp::To(Point { y: 0, .. }) | ScrollOp::Top => {
                context.update(paged, |pane: &mut PagedImagePane| {
                    pane.jump_to_page(0);
                })?;
            }
            ScrollOp::To(Point { y: u32::MAX, .. }) | ScrollOp::Bottom => {
                context.update(paged, |pane: &mut PagedImagePane| {
                    let last = pane.page_count().saturating_sub(1);
                    pane.jump_to_page(last);
                })?;
            }
            ScrollOp::By(_, dy) if dy != 0 => {
                let dir = if dy > 0 {
                    ScrollDirection::Down
                } else {
                    ScrollDirection::Up
                };
                pan_attached(context, node, dir)?;
            }
            ScrollOp::Lines(dir, _) => {
                pan_attached(context, node, dir)?;
            }
            _ => {}
        }
        return Ok(());
    }
    if let Ok(strip) = context.typed_id::<FilmstripPane>(node)
        && context.with_widget_mut(strip, |pane: &mut FilmstripPane, ctx| {
            pane.scroll_inspect(ctx, op)
        })?
    {
        return Ok(());
    }
    context.scroll_node(node, op).map(drop)
}

/// Refit a zoomed attached visual pin or leave single-frame inspect mode on
/// `Esc`. Return whether anything was cancelled.
fn cancel_attached(context: &mut dyn Context, node: NodeId) -> Result<bool> {
    if let Ok(image) = context.typed_id::<ImageView>(node) {
        let zoomed = context.view_of(node).is_some_and(|view| {
            let size = view.content_size();
            view.canvas.w > size.w || view.canvas.h > size.h
        });
        if zoomed {
            context.with_widget_mut(image, |image: &mut ImageView, ctx| image.fit(ctx))?;
            return Ok(true);
        }
    } else if let Ok(anim) = context.typed_id::<AnimatedImagePane>(node) {
        let zoomed =
            context.with_widget(anim, |pane: &AnimatedImagePane| Ok(pane.is_zoomed(context)))?;
        if zoomed {
            context.with_widget_mut(anim, |pane: &mut AnimatedImagePane, ctx| pane.fit(ctx))?;
            return Ok(true);
        }
    } else if let Ok(paged) = context.typed_id::<PagedImagePane>(node) {
        let zoomed =
            context.with_widget(paged, |pane: &PagedImagePane| Ok(pane.is_zoomed(context)))?;
        if zoomed {
            context.with_widget_mut(paged, |pane: &mut PagedImagePane, ctx| pane.fit(ctx))?;
            return Ok(true);
        }
    } else if let Ok(strip) = context.typed_id::<FilmstripPane>(node) {
        if context.with_widget_mut(strip, |pane: &mut FilmstripPane, ctx| {
            pane.stop_playback(ctx, true)
        })? {
            return Ok(true);
        }
        let zoomed = context.with_widget(strip, |pane: &FilmstripPane| {
            Ok(pane.is_inspect_zoomed(context))
        })?;
        if zoomed {
            context.with_widget_mut(strip, |pane: &mut FilmstripPane, ctx| pane.fit(ctx))?;
            return Ok(true);
        }
        if context.with_widget_mut(strip, |pane: &mut FilmstripPane, ctx| {
            pane.leave_inspect(ctx)
        })? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Return the cells that one step in `dir` scrolls `node`: a line up or
/// down, and a quarter of the node's width sideways. A long line then reads
/// in a few steps, and each step keeps most of the text in view.
fn scroll_step(context: &dyn ViewContext, node: NodeId, dir: ScrollDirection) -> u32 {
    match dir {
        ScrollDirection::Up | ScrollDirection::Down => 1,
        ScrollDirection::Left | ScrollDirection::Right => context
            .view_of(node)
            .map_or(1, |view| (view.content_size().w / 4).max(1)),
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, fmt::Write as _, path::PathBuf, sync::Arc, time::Duration};

    use canopy::{
        Widget,
        geom::{Point, Size},
        input::key::{Key, KeyCode},
        layout::Layout,
        style::themes,
        testing::harness::Harness,
    };
    use canopy_markdown::{executor::ExecutorOptions, host::Reply};
    use canopy_widgets::{Input, scrollbar::ScrollbarGlyphs};
    use tempfile::tempdir;

    use super::*;
    use crate::{
        FindMode,
        column_metadata::{ChangeLabel, Column},
        entry::Order,
        test_support::{
            browser, colors_of, column_of, column_widths, copies, last_copy, mouse_at,
            numbered_browser, test_tree, wait_for_view,
        },
    };

    /// How long a test waits for the browser's workers.
    const WAIT: Duration = Duration::from_secs(5);

    /// Put `view` first in the view order.
    fn prefer(browser: &mut FileSelect, context: &mut dyn Context, view: View) -> Result<()> {
        let order = browser.options.applied().view.order.with_first(view);
        browser.write_options(context, move |options| options.view.order = order)
    }

    /// Return the row of the view search bar, or empty text while it
    /// hides.
    fn search_row(harness: &Harness) -> String {
        harness
            .tbuf()
            .lines()
            .into_iter()
            .find(|line| line.contains(" / "))
            .unwrap_or_default()
    }

    /// Thumb glyph a divider draws.
    const THUMB: char = ScrollbarGlyphs::THIN.thumb_vertical;
    /// Track glyph a divider draws around the thumb.
    const TRACK: char = ScrollbarGlyphs::THIN.track_vertical;

    /// Return the number of matches of the view's search.
    fn view_search_matches(harness: &mut Harness) -> canopy::error::Result<usize> {
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.search_matches(context)
        })
    }

    /// Return the text view's scroll offset.
    fn view_offset(harness: &mut Harness) -> usize {
        harness
            .with_root_widget_context(|selector: &mut FileSelect, context| {
                Ok(selector.view_offset(context))
            })
            .expect("the browser is mounted")
    }

    /// Return the foreground color rendered under `text`.
    fn color_of(harness: &Harness, text: &str) -> Option<canopy::style::Color> {
        colors_of(harness, text).map(|(fg, _)| fg)
    }

    /// Send each character of `text` as a key.
    fn type_text(harness: &mut Harness, text: &str) -> anyhow::Result<()> {
        for character in text.chars() {
            harness.key(character)?;
        }
        Ok(())
    }

    /// Return whether the screen shows the test swatch: some cell takes its
    /// red quadrant, whatever glyph the mosaic chose for it.
    fn shows_swatch(harness: &Harness) -> bool {
        let buf = harness.buf();
        let size = buf.size();
        (0..size.h).any(|y| {
            (0..size.w).any(|x| {
                buf.get(Point { x, y }).is_some_and(|cell| {
                    [cell.style.fg, cell.style.bg].iter().any(|color| {
                        let (r, g, b) = color.rgb();
                        r > 200 && g < 100 && b < 100
                    })
                })
            })
        })
    }

    /// Return the scrollbar column, one character per row inside the frame.
    fn scrollbar(harness: &Harness) -> String {
        let lines = harness.tbuf().lines();
        lines[2..lines.len() - 2]
            .iter()
            .filter_map(|line| line.chars().last())
            .collect()
    }

    /// Drive the reader's production queue deterministically, including
    /// publications scheduled by the preceding render. The one wait is for
    /// the link worker's reply to a followed link.
    fn settle_markdown(
        harness: &mut Harness,
        driver: &canopy_markdown::executor::ManualExecutor,
    ) -> anyhow::Result<()> {
        // A followed link waits for the link worker's reply.
        harness.wait_until(WAIT, |harness| {
            driver.run_until_idle();
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.poll_markdown(context)?;
                Ok(browser.links.follows.is_empty())
            })
        })?;
        for _ in 0..16 {
            driver.run_until_idle();
            harness.with_root_widget_context(
                |browser: &mut FileSelect, context: &mut dyn Context| {
                    context.with_widget_mut(
                        browser.nodes()?.markdown,
                        |reader: &mut Markdown, context| {
                            reader.poll(context)?;
                            Ok(())
                        },
                    )?;
                    browser.poll_markdown(context)
                },
            )?;
            harness.render()?;
            let ready = harness.with_root_widget_context(
                |browser: &mut FileSelect, context: &mut dyn Context| {
                    context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                        Ok(reader.ready())
                    })
                },
            )?;
            if ready {
                return Ok(());
            }
        }
        let state = harness.with_root_widget_context(
            |browser: &mut FileSelect, context: &mut dyn Context| {
                context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                    Ok(format!(
                        "view={:?}, requested={:?}, accepted={}, displayed={}, action={}",
                        reader.view_type(),
                        reader.requested_view_type(),
                        reader.accepted_revision(),
                        reader.displayed_revision(),
                        reader.action_status()
                    ))
                })
            },
        )?;
        anyhow::bail!(
            "Markdown did not settle after sixteen deterministic publication turns: {state}"
        )
    }

    /// Build a browser of `root` whose readers run on a manual executor, in
    /// a harness of 100 by 20.
    fn manual_browser(
        root: &Path,
    ) -> anyhow::Result<(Harness, canopy_markdown::executor::ManualExecutor)> {
        let (executor, driver) =
            canopy_markdown::executor::MarkdownExecutor::manual(ExecutorOptions::default());
        let browser = FileSelect::new(root)?.with_markdown_executor(executor);
        let harness = Harness::builder(browser)
            .register::<FileSelect>()
            .size(100, 20)
            .build()?;
        Ok((harness, driver))
    }

    fn markdown_action(
        harness: &mut Harness,
        driver: &canopy_markdown::executor::ManualExecutor,
        action: impl FnOnce(&mut FileSelect, &mut dyn Context) -> Result<()>,
    ) -> anyhow::Result<()> {
        harness.with_root_widget_context(action)?;
        settle_markdown(harness, driver)
    }

    /// An SVG drawing of a red bar, twice as wide as it is tall.
    const RED_DRAWING: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20">
        <rect width="40" height="20" fill="#e01010"/>
    </svg>"##;

    #[test]
    fn a_drawing_shows_as_an_image_or_its_source_and_copies_as_it_shows() -> anyhow::Result<()> {
        let (_root, mut harness, _driver) = copy_fixture()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "drawing.svg".into())
        })?;
        wait_for_view(&mut harness)?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.views()),
            ["pretty", "raw"]
        );
        assert!(shows_swatch(&harness), "the drawing renders");
        let image = panes(&mut harness).image;
        let size = harness.with_widget(image, |view: &mut ImageView| view.image_size());
        assert_eq!(
            size,
            Size::new(1024, 512),
            "a drawing fills the view's bounds"
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.copy_file(context)
        })?;
        assert_eq!(last_copy(&harness).as_deref(), Some("image:40x20"));

        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.pick_view(context, Some("raw".into()))
        })?;
        wait_for_view(&mut harness)?;
        assert!(!shows_swatch(&harness), "the source replaces the drawing");
        assert!(harness.buf().screen_text().contains("<svg"));
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.copy_file(context)
        })?;
        assert_eq!(
            last_copy(&harness).as_deref(),
            Some(RED_DRAWING),
            "the source copies as text"
        );

        // The pick passes over an image without a raw view, which copies as
        // a picture, and holds for the next drawing.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "swatch.png".into())?;
            browser.copy_file(context)
        })?;
        assert_eq!(last_copy(&harness).as_deref(), Some("image:24x16"));
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.view()),
            "pretty"
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "drawing.svg".into())
        })?;
        wait_for_view(&mut harness)?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.view()),
            "raw"
        );
        Ok(())
    }

    /// A browser over files of each kind.
    fn copy_fixture() -> anyhow::Result<(
        tempfile::TempDir,
        Harness,
        canopy_markdown::executor::ManualExecutor,
    )> {
        let root = tempdir()?;
        fs::write(root.path().join("notes.txt"), "one\ntwo\n")?;
        fs::write(root.path().join("blob.bin"), b"a\0b")?;
        fs::write(root.path().join("guide.md"), "[next](other.md)\n")?;
        fs::write(
            root.path().join("table.md"),
            "| a | b |\n| - | - |\n| 1 | 2 |\n",
        )?;
        fs::copy(
            test_tree().join("swatch.png"),
            root.path().join("swatch.png"),
        )?;
        fs::write(root.path().join("drawing.svg"), RED_DRAWING)?;
        fs::create_dir(root.path().join("sub"))?;
        let (harness, driver) = manual_browser(root.path())?;
        Ok((root, harness, driver))
    }

    /// Return the newest notice's message.
    fn newest_notice(harness: &Harness) -> String {
        harness
            .canopy
            .notices()
            .last()
            .map_or_else(String::new, |notice| notice.message.clone())
    }

    #[test]
    fn copy_takes_the_selected_file_or_its_path_and_says_so() -> anyhow::Result<()> {
        let (root, mut harness, driver) = copy_fixture()?;
        let copy = |harness: &mut Harness, name: &str| -> anyhow::Result<()> {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.select_named(context, name.into())?;
                browser.copy_file(context)
            })?;
            Ok(())
        };

        copy(&mut harness, "notes.txt")?;
        assert_eq!(
            last_copy(&harness).as_deref(),
            Some("one\ntwo\n"),
            "a file copies its text"
        );
        assert_eq!(newest_notice(&harness), "copied notes.txt");

        copy(&mut harness, "swatch.png")?;
        assert_eq!(
            last_copy(&harness).as_deref(),
            Some("image:24x16"),
            "an image copies as one"
        );
        assert_eq!(newest_notice(&harness), "copied image swatch.png");

        for (name, refusal) in [
            ("blob.bin", "a binary file has no text"),
            ("sub", "a directory has no contents to copy"),
        ] {
            copy(&mut harness, name)?;
            assert_eq!(newest_notice(&harness), refusal);
        }
        assert_eq!(copies(&harness).len(), 2, "refusals copy nothing");

        // From the listing, Markdown copies the file.
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "guide.md".into())
        })?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.copy_file(context)
        })?;
        assert_eq!(last_copy(&harness).as_deref(), Some("[next](other.md)\n"));
        assert_eq!(newest_notice(&harness), "copied guide.md");

        // A path copies from the listing as from the view.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.copy_path(context)
        })?;
        let path = display_path(&root.path().canonicalize()?.join("guide.md"));
        assert_eq!(last_copy(&harness).as_deref(), Some(path.as_str()));
        assert_eq!(newest_notice(&harness), format!("copied {path}"));

        Ok(())
    }

    #[test]
    fn copy_takes_the_item_the_view_selects() -> anyhow::Result<()> {
        let (_root, mut harness, driver) = copy_fixture()?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "guide.md".into())
        })?;

        // Only a selected item in the view admits copying it.
        let item = |harness: &mut Harness| -> anyhow::Result<bool> {
            Ok(
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    Ok(browser.item_status(context)? == CommandStatus::Enabled)
                })?,
            )
        };
        assert!(!item(&mut harness)?, "the listing has no item");
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.focus_view(context)
        })?;
        assert!(!item(&mut harness)?, "reading selects nothing");

        // Interact marks the paragraph, which copies as its source.
        markdown_action(&mut harness, &driver, |browser, context| {
            context.with_widget_mut(
                browser.nodes()?.markdown,
                |reader: &mut Markdown, context| reader.interact(context),
            )
        })?;
        assert!(item(&mut harness)?, "Interact marks the paragraph");
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.copy_item(context)
        })?;
        assert_eq!(last_copy(&harness).as_deref(), Some("[next](other.md)"));

        // The next object is the link, which copies its target, while the
        // file still copies whole.
        markdown_action(&mut harness, &driver, |browser, context| {
            context.with_widget_mut(
                browser.nodes()?.markdown,
                |reader: &mut Markdown, context| reader.next_object(context, 1),
            )
        })?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.copy_item(context)
        })?;
        assert_eq!(
            last_copy(&harness).as_deref(),
            Some("other.md"),
            "the link copies its target"
        );
        assert_eq!(newest_notice(&harness), "copied 1 line");
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.copy_file(context)
        })?;
        assert_eq!(last_copy(&harness).as_deref(), Some("[next](other.md)\n"));

        // An open table's item is its cell under the cursor.
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "table.md".into())
        })?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.focus_view(context)?;
            context.with_widget_mut(
                browser.nodes()?.markdown,
                |reader: &mut Markdown, context| {
                    reader.interact(context)?;
                    reader.activate(context)
                },
            )
        })?;
        assert!(item(&mut harness)?, "an open table has an item");
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.copy_item(context)
        })?;
        let cell = last_copy(&harness).expect("the cell copies");
        assert!(["a", "b", "1", "2"].contains(&cell.trim()), "{cell:?}");
        Ok(())
    }

    #[test]
    fn copy_takes_the_document_of_a_served_reader_that_has_the_keys() -> anyhow::Result<()> {
        let (root, mut harness, driver) = copy_fixture()?;
        let guide = root.path().canonicalize()?.join("guide.md");
        let text = fs::read_to_string(&guide)?;

        // The listing selects one file, while a tab shows a reader of
        // another, as an audio editor's rendered view does, and has the keys.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "notes.txt".into())
        })?;
        let reader = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let reader = Markdown::new(text.clone(), browser.reader_options())?;
            let node = context.create_detached(reader)?;
            let footer = crate::PaneFooter {
                focused: " document".into(),
                unfocused: " browser".into(),
            };
            browser.add_tab(
                context,
                node.into(),
                "document",
                guide.clone(),
                footer,
                PaneKeys::Own,
            )?;
            browser.serve_reader(context, node, guide.clone())?;
            context.set_focus(node)?;
            Ok(node)
        })?;
        let settle = |harness: &mut Harness| -> anyhow::Result<()> {
            for _ in 0..16 {
                driver.run_until_idle();
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    context.with_widget_mut(reader, |reader: &mut Markdown, context| {
                        reader.poll(context).map(|_| ())
                    })?;
                    browser.poll_markdown(context)
                })?;
                harness.render()?;
            }
            Ok(())
        };
        settle(&mut harness)?;

        // Path and file take the reader's document, not the selected entry.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.copy_path(context)
        })?;
        assert_eq!(last_copy(&harness), Some(display_path(&guide)));
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.copy_file(context)
        })?;
        assert_eq!(last_copy(&harness).as_deref(), Some(text.as_str()));
        assert_eq!(newest_notice(&harness), "copied guide.md");

        // The selected item is the reader's: none while it reads, and the
        // marked block once its cursor is on.
        let item = |harness: &mut Harness| -> anyhow::Result<bool> {
            Ok(
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    Ok(browser.item_status(context)? == CommandStatus::Enabled)
                })?,
            )
        };
        assert!(!item(&mut harness)?, "reading selects nothing");
        harness.with_root_widget_context(|_: &mut FileSelect, context| {
            context.with_widget_mut(reader, |reader: &mut Markdown, context| {
                reader.interact(context)
            })
        })?;
        assert!(item(&mut harness)?, "the block cursor marks a block");
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.copy_item(context)
        })?;
        settle(&mut harness)?;
        assert_eq!(last_copy(&harness).as_deref(), Some("[next](other.md)"));
        Ok(())
    }

    #[test]
    fn markdown_copy_is_exact_and_each_action_runs_once() -> anyhow::Result<()> {
        let root = tempdir()?;
        let text = "# Exact\r\nA\tB\r\n[Web](https://example.com/explicit)\r\n";
        fs::write(root.path().join("guide.md"), text)?;
        let (mut harness, driver) = manual_browser(root.path())?;
        let opened = |harness: &Harness| harness.canopy.desktop_log().opened.clone();
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "guide.md".into())
        })?;
        assert!(copies(&harness).is_empty(), "loading is not an activation");
        assert!(opened(&harness).is_empty(), "loading opens no browser");
        markdown_action(&mut harness, &driver, |browser, context| {
            context.with_widget_mut(
                browser.nodes()?.markdown,
                |reader: &mut Markdown, context| reader.copy_source(context),
            )
        })?;
        assert_eq!(copies(&harness), [text]);
        settle_markdown(&mut harness, &driver)?;
        assert_eq!(
            copies(&harness).len(),
            1,
            "draining again never repeats an effect"
        );
        assert!(opened(&harness).is_empty(), "copy cannot open a browser");
        // An activated link opens at once.
        markdown_action(&mut harness, &driver, |browser, context| {
            context.with_widget_mut(
                browser.nodes()?.markdown,
                |reader: &mut Markdown, context| reader.activate(context),
            )
        })?;
        assert_eq!(opened(&harness), ["https://example.com/explicit"]);
        settle_markdown(&mut harness, &driver)?;
        assert_eq!(opened(&harness).len(), 1);
        Ok(())
    }

    /// A vault with a long daily note that links to a long work note.
    fn trajectory_vault(root: &Path) -> anyhow::Result<()> {
        fs::create_dir_all(root.join(".obsidian"))?;
        fs::create_dir_all(root.join("work"))?;
        fs::create_dir_all(root.join("daily"))?;
        fs::write(
            root.join("daily/today.md"),
            format!(
                "[[work/verber#Plans|Verber]] and [[#Tail]]\n\n{}## Tail\n\nTail text.\n",
                "Filler.\n\n".repeat(60)
            ),
        )?;
        fs::write(
            root.join("work/verber.md"),
            format!(
                "# Verber\n\n{}## Plans\n\nShip it.\n",
                "Filler.\n\n".repeat(60)
            ),
        )?;
        Ok(())
    }

    fn trajectory_browser(
        root: &Path,
    ) -> anyhow::Result<(Harness, canopy_markdown::executor::ManualExecutor)> {
        let (executor, driver) =
            canopy_markdown::executor::MarkdownExecutor::manual(ExecutorOptions::default());
        let mut browser = FileSelect::new(root.join("daily"))?.with_markdown_executor(executor);
        browser.set_notes_roots(Some(crate::test_support::vault_roots()));
        let mut harness = Harness::builder(browser)
            .register::<FileSelect>()
            .size(100, 20)
            .build()?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "today.md".into())?;
            browser.focus_view(context)
        })?;
        Ok((harness, driver))
    }

    #[test]
    fn back_returns_from_a_followed_link_to_the_same_place() -> anyhow::Result<()> {
        let vault = tempdir()?;
        trajectory_vault(vault.path())?;
        let (mut harness, driver) = trajectory_browser(vault.path())?;
        // Read to the end of today's note, then follow its link from there.
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.view_bottom(context)
        })?;
        assert!(harness.tbuf().contains_text("Tail text."));
        markdown_action(&mut harness, &driver, |browser, context| {
            context.with_widget_mut(
                browser.nodes()?.markdown,
                |reader: &mut Markdown, context| reader.activate(context),
            )
        })?;
        settle_markdown(&mut harness, &driver)?;
        assert!(harness.tbuf().contains_text("Ship it."));
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.back(context)
        })?;
        settle_markdown(&mut harness, &driver)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            assert_eq!(browser.selected_name(), "today.md");
            assert!(browser.view_focused(context), "the view keeps the keys");
            Ok(())
        })?;
        assert!(
            harness.tbuf().contains_text("Tail text."),
            "back restores the place the link left:\n{}",
            harness.tbuf().lines().join("\n")
        );
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.forward(context)
        })?;
        settle_markdown(&mut harness, &driver)?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(browser.selected_name(), "verber.md");
        });
        assert!(
            harness.tbuf().contains_text("Ship it."),
            "forward restores the place back left:\n{}",
            harness.tbuf().lines().join("\n")
        );
        Ok(())
    }

    #[test]
    fn a_followed_link_and_back_find_their_place_in_flat_style() -> anyhow::Result<()> {
        let vault = tempdir()?;
        trajectory_vault(vault.path())?;
        let (executor, driver) =
            canopy_markdown::executor::MarkdownExecutor::manual(ExecutorOptions::default());
        let mut browser =
            FileSelect::new(vault.path().join("daily"))?.with_markdown_executor(executor);
        browser.set_notes_roots(Some(crate::test_support::vault_roots()));
        let mut harness = Harness::builder(browser)
            .register::<FileSelect>()
            .size(100, 20)
            .build()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, true)
        })?;
        // A flat listing selects a file once the page that holds it arrives.
        let shows = |harness: &mut Harness, name: &str, text: &str| {
            harness.wait_until(WAIT, |harness| {
                driver.run_until_idle();
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    browser.poll_markdown(context)?;
                    Ok(browser.selected_name() == name)
                })?;
                Ok(harness.tbuf().contains_text(text))
            })
        };
        shows(&mut harness, "today.md", "Filler.")?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.focus_view(context)?;
            browser.view_bottom(context)
        })?;
        markdown_action(&mut harness, &driver, |browser, context| {
            context.with_widget_mut(
                browser.nodes()?.markdown,
                |reader: &mut Markdown, context| reader.activate(context),
            )
        })?;
        shows(&mut harness, "verber.md", "Ship it.")?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.back(context)
        })?;
        shows(&mut harness, "today.md", "Tail text.")?;
        Ok(())
    }

    #[test]
    fn back_falls_back_when_its_file_or_directory_is_gone() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir_all(root.path().join("sub/deeper"))?;
        for file in ["a.txt", "b.txt", "sub/deeper/c.txt"] {
            fs::write(root.path().join(file), "text\n")?;
        }
        let mut harness = browser(root.path(), 100, 20)?;
        let read = |harness: &mut Harness, directory: &Path, name: &str| {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.go_to(context, directory, Some(name))?;
                browser.focus_view(context)
            })
        };
        let canonical = fs::canonicalize(root.path())?;
        // A gone file leaves its directory, with the listing keyed.
        read(&mut harness, &canonical, "a.txt")?;
        read(&mut harness, &canonical, "b.txt")?;
        fs::remove_file(root.path().join("a.txt"))?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.back(context)?;
            assert_eq!(browser.current_dir, canonical);
            assert!(!browser.view_focused(context));
            Ok(())
        })?;
        // A gone directory chain falls back to its nearest existing ancestor.
        read(&mut harness, &canonical.join("sub/deeper"), "c.txt")?;
        read(&mut harness, &canonical, "b.txt")?;
        fs::remove_dir_all(root.path().join("sub"))?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.back(context)?;
            assert_eq!(browser.current_dir, canonical);
            assert!(!browser.view_focused(context));
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn back_shows_a_note_in_the_view_that_the_order_gives() -> anyhow::Result<()> {
        let vault = tempdir()?;
        trajectory_vault(vault.path())?;
        // Today's note is read rendered, which the history records.
        let (mut harness, driver) = trajectory_browser(vault.path())?;
        // The user then puts raw first, and reads another note in it.
        markdown_action(&mut harness, &driver, |browser, context| {
            prefer(browser, context, View::Raw)
        })?;
        let work = fs::canonicalize(vault.path().join("work"))?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.go_to(context, &work, Some("verber.md"))?;
            browser.focus_view(context)
        })?;
        let shown = |harness: &mut Harness| {
            harness.with_root_widget(|browser: &mut FileSelect| {
                (browser.selected_name(), browser.view(), browser.view_pane)
            })
        };
        assert_eq!(
            shown(&mut harness),
            ("verber.md".into(), "raw".into(), ViewPane::Text)
        );

        // Back, past the listing that selected verber, restores today's
        // note, and the order still chooses its view.
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.back(context)?;
            browser.back(context)
        })?;
        settle_markdown(&mut harness, &driver)?;
        assert_eq!(
            shown(&mut harness),
            ("today.md".into(), "raw".into(), ViewPane::Text)
        );
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.forward(context)?;
            browser.forward(context)
        })?;
        settle_markdown(&mut harness, &driver)?;
        assert_eq!(
            shown(&mut harness),
            ("verber.md".into(), "raw".into(), ViewPane::Text)
        );
        Ok(())
    }

    #[test]
    fn back_returns_from_a_jump_inside_a_note() -> anyhow::Result<()> {
        let vault = tempdir()?;
        trajectory_vault(vault.path())?;
        let (mut harness, driver) = trajectory_browser(vault.path())?;
        // The second link jumps to this note's own Tail heading.
        markdown_action(&mut harness, &driver, |browser, context| {
            context.with_widget_mut(
                browser.nodes()?.markdown,
                |reader: &mut Markdown, context| {
                    reader.next_object(context, 1)?;
                    reader.next_object(context, 1)?;
                    reader.activate(context)
                },
            )
        })?;
        settle_markdown(&mut harness, &driver)?;
        assert!(harness.tbuf().contains_text("Tail text."));
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.back(context)
        })?;
        settle_markdown(&mut harness, &driver)?;
        assert!(
            harness.tbuf().contains_text("Verber and Tail"),
            "back returns to the top of the note:\n{}",
            harness.tbuf().lines().join("\n")
        );
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(browser.selected_name(), "today.md");
        });
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn markdown_embeds_load_their_images_and_notes_from_the_vault() -> anyhow::Result<()> {
        let vault = tempdir()?;
        let root = vault.path();
        fs::create_dir_all(root.join(".obsidian"))?;
        fs::create_dir_all(root.join("attachments"))?;
        fs::copy(
            test_tree().join("swatch.png"),
            root.join("attachments/swatch.png"),
        )?;
        fs::write(root.join("attachments/bar.svg"), RED_DRAWING)?;
        // A link out of the vault is refused, and a pipe inside it, which has
        // no length to bound its read by, is never read.
        std::os::unix::fs::symlink("/dev/zero", root.join("attachments/zero.png"))?;
        let made = std::process::Command::new("mkfifo")
            .arg(root.join("attachments/pipe.png"))
            .status()?;
        anyhow::ensure!(made.success(), "mkfifo makes a pipe");
        fs::write(
            root.join("note.md"),
            "Before.\n\n![[swatch.png|160]]\n\n![[bar.svg]]\n\n![[missing.png]]\n\n![](attachments/zero.png)\n\n![](attachments/pipe.png)\n\n![[other#Plans]]\n\nSee [[other]] and [[nowhere]].\n",
        )?;
        fs::create_dir_all(root.join("deep"))?;
        fs::write(
            root.join("deep/other.md"),
            "# Other\n\n## Plans\n\nShip the embed.\n\n## Later\n\nNot embedded.\n",
        )?;
        let (executor, driver) =
            canopy_markdown::executor::MarkdownExecutor::manual(ExecutorOptions::default());
        let mut browser = FileSelect::new(root)?.with_markdown_executor(executor);
        browser.set_notes_roots(Some(crate::test_support::vault_roots()));
        let mut harness = Harness::builder(browser)
            .register::<FileSelect>()
            .size(100, 44)
            .build()?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "note.md".into())
        })?;
        // The worker finds the image by name in the vault and decodes it.
        harness.wait_until(WAIT, |harness| {
            driver.run_until_idle();
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.poll_markdown(context)?;
                context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                    Ok(!reader.resources_pending())
                })
            })
        })?;
        settle_markdown(&mut harness, &driver)?;
        let screen = harness.tbuf().lines().join("\n");
        assert!(
            !screen.contains("swatch.png") && !screen.contains("bar.svg"),
            "the images replace their text:\n{screen}"
        );
        assert!(
            screen.contains("not found"),
            "a missing image says so:\n{screen}"
        );
        assert!(
            screen.contains("outside the notes root"),
            "a link out of the vault is refused:\n{screen}"
        );
        assert!(
            screen.contains("not a file"),
            "a pipe is never read:\n{screen}"
        );
        // A link to nothing shows faint; a link to a note does not.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                assert!(reader.link_missing("nowhere"));
                assert!(!reader.link_missing("other"));
                Ok(())
            })
        })?;
        assert!(
            screen.contains("Ship the embed.") && !screen.contains("Not embedded."),
            "a note embed shows its section, found by name in the vault:\n{screen}"
        );
        Ok(())
    }

    #[test]
    fn a_note_created_in_the_vault_stops_its_link_showing_faint() -> anyhow::Result<()> {
        let vault = tempdir()?;
        let root = fs::canonicalize(vault.path())?;
        fs::create_dir_all(root.join(".obsidian"))?;
        fs::create_dir_all(root.join("deep"))?;
        fs::write(root.join("note.md"), "See [[later]].\n")?;
        let (executor, driver) =
            canopy_markdown::executor::MarkdownExecutor::manual(ExecutorOptions::default());
        let feed = crate::feed::testing::ScriptedFeed::default();
        let mut browser = FileSelect::new(&root)?.with_markdown_executor(executor);
        browser.set_notes_roots(Some(crate::test_support::vault_roots()));
        browser.set_watch_feed(Some(Box::new(feed.clone())));
        let mut harness = Harness::builder(browser)
            .register::<FileSelect>()
            .size(100, 20)
            .build()?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "note.md".into())
        })?;
        harness.wait_until(WAIT, |harness| {
            driver.run_until_idle();
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.poll_markdown(context)?;
                context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                    Ok(!reader.resources_pending() && reader.link_missing("later"))
                })
            })
        })?;
        assert!(
            feed.watched().contains(&(root.clone(), true)),
            "the vault is watched as a tree: {:?}",
            feed.watched()
        );
        fs::write(root.join("deep/later.md"), "Later.\n")?;
        feed.change(&root.join("deep/later.md"));
        harness.wait_until(WAIT, |harness| {
            driver.run_until_idle();
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.poll_markdown(context)?;
                context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                    Ok(!reader.resources_pending() && !reader.link_missing("later"))
                })
            })
        })?;
        Ok(())
    }

    #[test]
    fn the_link_watch_drops_changes_in_directories_git_ignores() -> anyhow::Result<()> {
        let site = tempdir()?;
        let root = fs::canonicalize(site.path())?;
        fs::create_dir_all(root.join(".git"))?;
        fs::create_dir_all(root.join("target/debug"))?;
        fs::write(root.join(".gitignore"), "target/\n")?;
        fs::write(root.join("note.md"), "See [[later]].\n")?;
        let (executor, driver) =
            canopy_markdown::executor::MarkdownExecutor::manual(ExecutorOptions::default());
        let feed = crate::feed::testing::ScriptedFeed::default();
        let mut browser = FileSelect::new(&root)?.with_markdown_executor(executor);
        let notes_root = root.clone();
        browser.set_notes_roots(Some(Box::new(move |_: &Path| {
            Some(crate::NotesRoot {
                path: notes_root.clone(),
                search: true,
            })
        })));
        browser.set_watch_feed(Some(Box::new(feed.clone())));
        let mut harness = Harness::builder(browser)
            .register::<FileSelect>()
            .size(100, 20)
            .build()?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "note.md".into())
        })?;
        harness.wait_until(WAIT, |harness| {
            driver.run_until_idle();
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.poll_markdown(context)?;
                context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                    Ok(!reader.resources_pending() && reader.link_missing("later"))
                })
            })
        })?;
        assert_eq!(
            feed.reports(&root, &root.join("target/debug/out.md")),
            Some(false),
            "build output Git ignores is not news"
        );
        assert_eq!(feed.reports(&root, &root.join("later.md")), Some(true));
        Ok(())
    }

    /// A vault with two notes, each embedding an image in a directory of
    /// its own, and a browser over it with a scripted feed.
    fn image_vault() -> anyhow::Result<(
        tempfile::TempDir,
        PathBuf,
        Harness,
        canopy_markdown::executor::ManualExecutor,
        crate::feed::testing::ScriptedFeed,
    )> {
        let vault = tempdir()?;
        let root = fs::canonicalize(vault.path())?;
        fs::create_dir_all(root.join(".obsidian"))?;
        let swatch = test_tree().join("swatch.png");
        for (note, directory) in [("one.md", "a"), ("two.md", "b")] {
            fs::create_dir_all(root.join(directory))?;
            fs::copy(&swatch, root.join(directory).join("image.png"))?;
            fs::write(root.join(note), format!("![]({directory}/image.png)\n"))?;
        }
        let (executor, driver) =
            canopy_markdown::executor::MarkdownExecutor::manual(ExecutorOptions::default());
        let feed = crate::feed::testing::ScriptedFeed::default();
        let mut browser = FileSelect::new(&root)?.with_markdown_executor(executor);
        browser.set_notes_roots(Some(crate::test_support::vault_roots()));
        browser.set_watch_feed(Some(Box::new(feed.clone())));
        let harness = Harness::builder(browser)
            .register::<FileSelect>()
            .size(100, 30)
            .build()?;
        Ok((vault, root, harness, driver, feed))
    }

    /// Turn the harness until the reader has its resources and the browser
    /// follows the directory of one image.
    fn images_settled(
        harness: &mut Harness,
        driver: &canopy_markdown::executor::ManualExecutor,
    ) -> anyhow::Result<()> {
        harness.wait_until(WAIT, |harness| {
            driver.run_until_idle();
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.poll_markdown(context)?;
                let followed = browser.links.images.directories.len();
                context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                    Ok(!reader.resources_pending() && followed == 1)
                })
            })
        })?;
        Ok(())
    }

    #[test]
    fn the_first_images_of_a_new_note_keep_their_watches() -> anyhow::Result<()> {
        let (_vault, root, mut harness, driver, feed) = image_vault()?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "one.md".into())
        })?;
        images_settled(&mut harness, &driver)?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "two.md".into())
        })?;
        images_settled(&mut harness, &driver)?;
        assert!(feed.watched().contains(&(root.join("b"), false)));
        assert!(!feed.watched().contains(&(root.join("a"), false)));
        Ok(())
    }

    #[test]
    fn a_note_that_no_longer_shows_lets_its_images_go() -> anyhow::Result<()> {
        let (_vault, root, mut harness, driver, feed) = image_vault()?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "one.md".into())
        })?;
        images_settled(&mut harness, &driver)?;
        assert!(feed.watched().contains(&(root.join("a"), false)));
        // The directory's listing takes the view, and the reader hides.
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "b".into())?;
            browser.poll_markdown(context)
        })?;
        assert!(!feed.watched().contains(&(root.join("a"), false)));
        // The note follows its images again when it shows again.
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "one.md".into())
        })?;
        images_settled(&mut harness, &driver)?;
        assert!(feed.watched().contains(&(root.join("a"), false)));
        Ok(())
    }

    #[test]
    fn a_feed_swap_watches_the_images_through_the_new_feed() -> anyhow::Result<()> {
        let (_vault, root, mut harness, driver, feed) = image_vault()?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "one.md".into())
        })?;
        images_settled(&mut harness, &driver)?;
        let swapped = crate::feed::testing::ScriptedFeed::default();
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.set_watch_feed(Some(Box::new(swapped.clone())));
            browser.poll_markdown(context)
        })?;
        assert!(
            !feed.watched().contains(&(root.join("a"), false)),
            "the old feed lets go"
        );
        assert!(swapped.watched().contains(&(root.join("a"), false)));
        Ok(())
    }

    #[test]
    fn a_worker_death_answers_every_outstanding_load() -> anyhow::Result<()> {
        let (_vault, _root, mut harness, driver, _feed) = image_vault()?;
        // The worker takes the note's loads, then stops before it answers.
        let release = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let release = browser.hold_loader(context)?;
            browser.select_named(context, "one.md".into())?;
            Ok(release)
        })?;
        harness.wait_until(WAIT, |harness| {
            driver.run_until_idle();
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.poll_markdown(context)?;
                Ok(!browser.links.loads.is_empty())
            })
        })?;
        harness.with_root_widget(|browser: &mut FileSelect| browser.kill_loader());
        drop(release);
        harness.wait_until(WAIT, |harness| {
            driver.run_until_idle();
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.poll_markdown(context)?;
                let answered = browser.links.loads.is_empty() && browser.links.lost.is_empty();
                context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                    Ok(answered && !reader.resources_pending())
                })
            })
        })?;
        Ok(())
    }

    #[test]
    fn a_change_in_one_image_directory_rechecks_only_its_images() -> anyhow::Result<()> {
        let vault = tempdir()?;
        let root = fs::canonicalize(vault.path())?;
        fs::create_dir_all(root.join(".obsidian"))?;
        let swatch = test_tree().join("swatch.png");
        for directory in ["a", "b"] {
            fs::create_dir_all(root.join(directory))?;
        }
        fs::copy(&swatch, root.join("a/one.png"))?;
        fs::copy(&swatch, root.join("b/two.png"))?;
        fs::copy(&swatch, root.join("b/three.png"))?;
        fs::write(
            root.join("note.md"),
            "![](a/one.png)\n\n![](b/two.png)\n\n![](b/three.png)\n",
        )?;
        fs::write(root.join("other.md"), "Plain.\n")?;
        let (executor, driver) =
            canopy_markdown::executor::MarkdownExecutor::manual(ExecutorOptions::default());
        let feed = crate::feed::testing::ScriptedFeed::default();
        let mut browser = FileSelect::new(&root)?.with_markdown_executor(executor);
        browser.set_notes_roots(Some(crate::test_support::vault_roots()));
        browser.set_watch_feed(Some(Box::new(feed.clone())));
        let mut harness = Harness::builder(browser)
            .register::<FileSelect>()
            .size(100, 30)
            .build()?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "note.md".into())
        })?;
        let settled = |harness: &mut Harness| {
            harness.wait_until(WAIT, |harness| {
                driver.run_until_idle();
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    browser.poll_markdown(context)?;
                    let followed = browser
                        .links
                        .images
                        .directories
                        .iter()
                        .map(|(_, destinations, _)| destinations.len())
                        .sum::<usize>();
                    context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                        Ok(!reader.resources_pending() && followed == 3)
                    })
                })
            })
        };
        settled(&mut harness)?;
        assert!(feed.watched().contains(&(root.join("a"), false)));
        assert!(feed.watched().contains(&(root.join("b"), false)));

        // Two changes in b arrive together and recheck its images once.
        feed.change(&root.join("b/two.png"));
        feed.change(&root.join("b/three.png"));
        settled(&mut harness)?;
        let rechecks = harness
            .with_root_widget(|browser: &mut FileSelect| browser.links.images.rechecks.clone());
        assert_eq!(
            rechecks,
            [vec!["b/three.png".to_owned(), "b/two.png".to_owned()]]
        );

        // An image that goes shows as missing.
        fs::remove_file(root.join("a/one.png"))?;
        feed.change(&root.join("a/one.png"));
        // The recheck drops the image's answer, so the reader waits on the
        // worker until the new answer arrives.
        harness.wait_until(WAIT, |harness| {
            driver.run_until_idle();
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.poll_markdown(context)?;
                let rechecked = browser.links.images.rechecks.len() == 2;
                context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                    Ok(rechecked && !reader.resources_pending())
                })
            })
        })?;
        settle_markdown(&mut harness, &driver)?;
        assert!(harness.tbuf().contains_text("not found"));

        // Another document drops the watches.
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "other.md".into())
        })?;
        settle_markdown(&mut harness, &driver)?;
        assert!(!feed.watched().contains(&(root.join("b"), false)));
        Ok(())
    }

    #[test]
    fn markdown_links_follow_into_the_vault_and_reveal_their_heading() -> anyhow::Result<()> {
        let vault = tempdir()?;
        let root = vault.path();
        fs::create_dir_all(root.join(".obsidian"))?;
        fs::create_dir_all(root.join("work"))?;
        fs::create_dir_all(root.join("daily"))?;
        fs::write(
            root.join("daily/today.md"),
            "Plans live in [[work/verber#Plans|Verber]].\n",
        )?;
        fs::write(
            root.join("work/verber.md"),
            format!(
                "# Verber\n\n{}## Plans\n\nShip it.\n",
                "Filler.\n\n".repeat(60)
            ),
        )?;
        let (executor, driver) =
            canopy_markdown::executor::MarkdownExecutor::manual(ExecutorOptions::default());
        let mut browser = FileSelect::new(root.join("daily"))?.with_markdown_executor(executor);
        browser.set_notes_roots(Some(crate::test_support::vault_roots()));
        // Install the reader's default Tab and Enter bindings.
        let mut harness = Harness::builder(browser)
            .register::<FileSelect>()
            .script("markdown-defaults", "markdown.default_bindings()")
            .size(100, 20)
            .build()?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "today.md".into())?;
            browser.focus_view(context)
        })?;
        // Tab selects the link, and Enter follows it.
        harness.script("canopy.send_key('Tab'); canopy.send_key('Enter')")?;
        settle_markdown(&mut harness, &driver)?;
        let work = fs::canonicalize(root.join("work"))?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            assert_eq!(browser.current_dir, work);
            assert_eq!(browser.selected_name(), "verber.md");
            assert!(browser.view_focused(context), "the view keeps the keys");
            Ok(())
        })?;
        assert!(
            harness.tbuf().contains_text("Ship it."),
            "the anchor's heading shows:\n{}",
            harness.tbuf().lines().join("\n")
        );
        Ok(())
    }

    /// A follow of `other.md` from `reader`, at its document now.
    fn pending_follow(
        context: &dyn ViewContext,
        reader: NodeId,
    ) -> Result<crate::embeds::PendingFollow> {
        let epoch = context.with_widget(reader, |reader: &Markdown| Ok(reader.epoch()))?;
        Ok(crate::embeds::PendingFollow {
            reader,
            id: 1,
            epoch,
            link: canopy_markdown::document::LocalLink {
                path: "other.md".into(),
                fragment: None,
                wiki: false,
            },
        })
    }

    /// Return whether `reply` refuses a follow for `reason`.
    fn refused(reply: &Reply, reason: &str) -> bool {
        matches!(reply, Reply::Refused(refusal) if refusal == reason)
    }

    #[test]
    fn a_follow_that_arrives_after_the_view_moved_on_goes_nowhere() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("note.md"), "See [other](other.md).\n")?;
        fs::write(root.path().join("other.md"), "# Other\n")?;
        fs::write(root.path().join("plain.txt"), "plain\n")?;
        let target = fs::canonicalize(root.path().join("other.md"))?;
        let (mut harness, driver) = manual_browser(root.path())?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "note.md".into())
        })?;
        // The follow leaves, then the user selects a text file, then the
        // worker answers.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let pending = pending_follow(context, browser.nodes()?.markdown)?;
            browser.select_named(context, "plain.txt".into())?;
            let outcome = browser.finish_follow(
                context,
                &pending,
                crate::links::Resolution::Found(target.clone()),
            );
            assert!(refused(&outcome, "the view moved on"));
            assert_eq!(browser.selected_name(), "plain.txt", "the browser stays");
            Ok(())
        })?;
        // A follow from the note that still shows goes where it leads.
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "note.md".into())
        })?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let pending = pending_follow(context, browser.nodes()?.markdown)?;
            let outcome = browser.finish_follow(
                context,
                &pending,
                crate::links::Resolution::Found(target.clone()),
            );
            assert!(matches!(outcome, Reply::Found));
            assert_eq!(browser.selected_name(), "other.md");
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn a_followed_link_whose_worker_answers_after_the_view_moved_on_goes_nowhere()
    -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("note.md"), "See [other](other.md).\n")?;
        fs::write(root.path().join("other.md"), "# Other\n")?;
        fs::write(root.path().join("plain.txt"), "plain\n")?;
        let (executor, driver) =
            canopy_markdown::executor::MarkdownExecutor::manual(ExecutorOptions::default());
        let browser = FileSelect::new(root.path())?.with_markdown_executor(executor);
        let mut harness = Harness::builder(browser)
            .register::<FileSelect>()
            .script("markdown-defaults", "markdown.default_bindings()")
            .size(100, 20)
            .build()?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "note.md".into())?;
            browser.focus_view(context)
        })?;
        // The worker holds the follow until the user has moved on.
        let release = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.hold_loader(context)
        })?;
        harness.script("canopy.send_key('Tab'); canopy.send_key('Enter')")?;
        harness.wait_until(WAIT, |harness| {
            driver.run_until_idle();
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.poll_markdown(context)?;
                Ok(!browser.links.follows.is_empty())
            })
        })?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "plain.txt".into())
        })?;
        drop(release);
        harness.wait_until(WAIT, |harness| {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.poll_markdown(context)?;
                Ok(browser.links.follows.is_empty())
            })
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "plain.txt",
            "the browser stays"
        );
        Ok(())
    }

    #[test]
    fn a_follow_from_a_hosted_reader_edited_since_goes_nowhere() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("note.md"), "See [other](other.md).\n")?;
        fs::write(root.path().join("other.md"), "# Other\n")?;
        fs::write(root.path().join("plain.txt"), "plain\n")?;
        let target = fs::canonicalize(root.path().join("other.md"))?;
        let mut harness = crate::test_support::browser(root.path(), 100, 20)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "plain.txt".into())?;
            let reader = Markdown::new("See [other](other.md).".into(), browser.reader_options())?;
            let reader = context.create_detached(reader)?;
            browser.add_tab(
                context,
                reader.into(),
                "note",
                root.path().join("note.md"),
                crate::PaneFooter::default(),
                crate::PaneKeys::Own,
            )?;
            browser.serve_reader(context, reader, root.path().join("note.md"))?;
            let pending = pending_follow(context, reader.into())?;
            // The user edits the document before the worker answers.
            context.with_widget_mut(reader, |reader: &mut Markdown, context| {
                reader.apply_edit(context, reader.epoch(), 0, 0, "Do ".into())
            })?;
            let outcome = browser.finish_follow(
                context,
                &pending,
                crate::links::Resolution::Found(target.clone()),
            );
            assert!(refused(&outcome, "the document changed"));
            assert_eq!(browser.selected_name(), "plain.txt", "the browser stays");

            // A follow from the document as it stands goes where it leads.
            let pending = pending_follow(context, reader.into())?;
            let outcome = browser.finish_follow(
                context,
                &pending,
                crate::links::Resolution::Found(target.clone()),
            );
            assert!(matches!(outcome, Reply::Found));
            assert_eq!(browser.selected_name(), "other.md");

            // A released reader's follow goes nowhere.
            browser.release_reader(reader);
            let outcome = browser.finish_follow(
                context,
                &pending,
                crate::links::Resolution::Found(target.clone()),
            );
            assert!(refused(&outcome, "the reader closed"));
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn a_markdown_reload_keeps_the_reading_position() -> anyhow::Result<()> {
        let root = tempdir()?;
        let path = root.path().join("guide.md");
        let body = (0..80).fold(String::new(), |body, n| {
            body + &format!("Paragraph {n}.\n\n")
        });
        fs::write(&path, format!("# Guide\n\n{body}"))?;
        let (mut harness, driver) = manual_browser(root.path())?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "guide.md".into())?;
            browser.focus_view(context)
        })?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.scroll_view(context, 40)
        })?;
        let first = |harness: &Harness| {
            harness
                .tbuf()
                .lines()
                .into_iter()
                .find_map(|line| {
                    let start = line.find("Paragraph ")?;
                    let end = start + line[start..].find('.')?;
                    Some(line[start..end].to_owned())
                })
                .unwrap_or_default()
        };
        let before = first(&harness);
        assert_ne!(before, "Paragraph 0", "the reader scrolled");

        // An edit above the reading position and one below it move its text.
        fs::write(
            &path,
            format!("# Guide\n\nAn added paragraph.\n\n{body}A last paragraph.\n"),
        )?;
        markdown_action(&mut harness, &driver, FileSelect::reload_view)?;
        assert!(harness.tbuf().contains_text("Paragraph"));
        assert_eq!(first(&harness), before, "the reader keeps its place");
        Ok(())
    }

    #[test]
    fn a_markdown_reload_after_an_unmatched_pending_view_keeps_the_reading_position()
    -> anyhow::Result<()> {
        let root = tempdir()?;
        let path = root.path().join("guide.md");
        let body = (0..80).fold(String::new(), |body, n| {
            body + &format!("Paragraph {n}.\n\n")
        });
        fs::write(&path, format!("# Guide\n\n{body}"))?;
        let (mut harness, driver) = manual_browser(root.path())?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "guide.md".into())?;
            browser.focus_view(context)
        })?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.scroll_view(context, 40)
        })?;
        let first = |harness: &Harness| {
            harness
                .tbuf()
                .lines()
                .into_iter()
                .find_map(|line| {
                    let start = line.find("Paragraph ")?;
                    let end = start + line[start..].find('.')?;
                    Some(line[start..end].to_owned())
                })
                .unwrap_or_default()
        };
        let before = first(&harness);
        assert_ne!(before, "Paragraph 0", "the reader scrolled");

        // A text position for this file waits, which a Markdown view never
        // takes, and then the file changes.
        fs::write(&path, format!("# Guide\n\nAn added paragraph.\n\n{body}"))?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.pending_view = Some(crate::trajectory::PendingView {
                path: browser.selected_path().expect("the guide"),
                target: crate::trajectory::PendingTarget::Spot(crate::trajectory::ViewSpot::Text {
                    line: 0,
                    horizontal: 0,
                }),
            });
            browser.reload_view(context)
        })?;
        assert_eq!(first(&harness), before, "the reader keeps its place");
        Ok(())
    }

    /// A browser over a Markdown guide, a text file, and a folder, with a
    /// manual Markdown executor.
    fn guide_browser() -> anyhow::Result<(
        tempfile::TempDir,
        Harness,
        canopy_markdown::executor::ManualExecutor,
    )> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("folder"))?;
        fs::write(
            root.path().join("guide.md"),
            "# Guide\n[Visible](hidden-destination)\nAlpha alpha\n",
        )?;
        fs::write(root.path().join("notes.txt"), "ordinary text\n")?;
        let (harness, driver) = manual_browser(root.path())?;
        Ok((root, harness, driver))
    }

    #[test]
    fn the_view_order_and_search_survive_other_entry_types() -> anyhow::Result<()> {
        let (_root, mut harness, driver) = guide_browser()?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "guide.md".into())
        })?;
        harness.with_root_widget_context(
            |browser: &mut FileSelect, context: &mut dyn Context| {
                assert_eq!(
                    (browser.view(), browser.views()),
                    ("pretty".into(), vec!["pretty".into(), "raw".into()])
                );
                assert!(!browser.view_focused(context));
                Ok(())
            },
        )?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.search_view(context, "hidden-destination".into())
        })?;
        assert_eq!(view_search_matches(&mut harness)?, 0);
        markdown_action(&mut harness, &driver, |browser, context| {
            prefer(browser, context, View::Raw)
        })?;
        harness.with_root_widget_context(
            |browser: &mut FileSelect, context: &mut dyn Context| {
                assert_eq!(
                    (browser.view(), browser.views()),
                    ("raw".into(), vec!["raw".into(), "pretty".into()])
                );
                assert_eq!(
                    browser.search_matches(context)?,
                    1,
                    "the raw view searches link destinations"
                );
                assert!(
                    !browser.view_focused(context),
                    "the order keeps listing focus"
                );
                Ok(())
            },
        )?;
        for (query, expected) in [("alpha", 2), ("Alpha", 1), ("[", 0)] {
            markdown_action(&mut harness, &driver, |browser, context| {
                browser.search_view(context, query.into())
            })?;
            assert_eq!(
                view_search_matches(&mut harness)?,
                expected,
                "smart-case regex {query}"
            );
        }
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.search_view(context, "alpha".into())?;
            browser.toggle_line_numbers(context)?;
            browser.toggle_wrap(context)
        })?;
        for name in ["notes.txt", "folder", "guide.md"] {
            markdown_action(&mut harness, &driver, |browser, context| {
                browser.select_named(context, name.into())
            })?;
        }
        harness.with_root_widget_context(
            |browser: &mut FileSelect, context: &mut dyn Context| {
                assert_eq!(browser.view(), "raw");
                assert_eq!(browser.search_matches(context)?, 2);
                assert!(browser.show_line_numbers());
                assert!(!browser.source_wrapped());
                browser.enter_view(context)?;
                assert_eq!(browser.panes(), 1);
                assert!(browser.view_focused(context));
                Ok(())
            },
        )?;
        for name in ["notes.txt", "folder", "guide.md"] {
            markdown_action(&mut harness, &driver, |browser, context| {
                browser.select_named(context, name.into())?;
                assert!(browser.view_focused(context), "view focus follows {name}");
                Ok(())
            })?;
        }
        markdown_action(&mut harness, &driver, |browser, context| {
            prefer(browser, context, View::Pretty)
        })?;
        harness.with_root_widget_context(
            |browser: &mut FileSelect, context: &mut dyn Context| {
                assert_eq!(browser.view(), "pretty");
                assert!(browser.view_focused(context));
                browser.back_from_view(context)?;
                assert_eq!(browser.panes(), 1, "the layout keeps the view alone");
                assert!(browser.view_focused(context), "the view keeps the keys");
                Ok(())
            },
        )?;
        Ok(())
    }

    #[test]
    fn partial_markdown_shows_raw_and_keeps_the_order() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("large.md"), "x".repeat(256 * 1024 + 1))?;
        fs::write(root.path().join("complete.md"), "# complete\n")?;
        let (mut harness, driver) = manual_browser(root.path())?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "large.md".into())
        })?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(browser.views(), ["raw"], "only a whole document renders");
            assert_eq!(browser.view(), "raw");
            assert_eq!(browser.view_pane, ViewPane::Text);
            assert_eq!(
                browser.options.applied().view.order,
                canopy_options::Order::default(),
                "the order stays as it was"
            );
            assert!(
                browser
                    .view_notice
                    .as_deref()
                    .expect("partial status")
                    .contains("bytes 0..262144")
            );
        });
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "complete.md".into())
        })?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(browser.view(), "pretty");
            assert!(browser.view_notice.is_none());
        });
        Ok(())
    }

    #[test]
    fn directory_refresh_retains_unchanged_markdown_reader_state() -> anyhow::Result<()> {
        let root = tempdir()?;
        let path = root.path().join("guide.md");
        fs::write(&path, "# Heading\n\nparagraph\n\n".repeat(100))?;
        let (mut harness, driver) = manual_browser(root.path())?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "guide.md".into())?;
            browser.focus_view(context)
        })?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.scroll_view(context, 30)?;
            context.with_widget_mut(
                browser.nodes()?.markdown,
                |reader: &mut Markdown, context| {
                    reader.select_text(context)?;
                    reader.inspect_source(context)
                },
            )
        })?;
        for _ in 0..16 {
            settle_markdown(&mut harness, &driver)?;
            if harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                    reader.inspector_ready(context)
                })
            })? {
                break;
            }
        }
        harness.script("canopy.assert(markdown.state().inspector_ready)")?;
        let (epoch, offset, focused) =
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                    Ok((
                        reader.epoch(),
                        reader.view_offset(context),
                        context.focused_node(),
                    ))
                })
            })?;
        assert!(offset > 0);
        fs::write(root.path().join("unrelated.txt"), "new file\n")?;
        markdown_action(&mut harness, &driver, |browser, context| {
            assert!(
                browser.view_file_unchanged(),
                "selected file stamp is unchanged"
            );
            let listing = crate::entry::read_listing(&browser.current_dir, browser.view.options())
                .map_err(canopy::error::Error::app)?;
            browser.refresh_listing(context, listing, crate::navigate::RefreshCause::Watch)?;
            assert_eq!(
                context.focused_node(),
                focused,
                "listing publication preserves focus"
            );
            context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                assert_eq!(reader.epoch(), epoch);
                Ok(())
            })
        })?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            assert!(
                browser
                    .directory
                    .entries
                    .iter()
                    .any(|entry| entry.name == "unrelated.txt")
            );
            assert_eq!(context.focused_node(), focused);
            context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                assert_eq!(reader.epoch(), epoch);
                assert_eq!(reader.view_offset(context), offset);
                Ok(())
            })
        })?;
        harness.script(
            "canopy.assert(markdown.state().inspector ~= nil)\ncanopy.assert(markdown.state().selection)",
        )?;
        // An actual selected-file change must still replace the reader.
        fs::write(&path, "# Changed\n\nChanged text.\n")?;
        markdown_action(&mut harness, &driver, |browser, context| {
            let listing = crate::entry::read_listing(&browser.current_dir, browser.view.options())
                .map_err(canopy::error::Error::app)?;
            browser.refresh_listing(context, listing, crate::navigate::RefreshCause::Watch)
        })?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                assert_ne!(reader.epoch(), epoch);
                Ok(())
            })
        })?;
        harness.script("canopy.assert(markdown.state().inspector == nil)")?;
        assert!(harness.tbuf().contains_text("Changed text"));
        Ok(())
    }

    #[test]
    fn partial_markdown_reload_dismisses_the_previous_inspector() -> anyhow::Result<()> {
        let root = tempdir()?;
        let path = root.path().join("guide.md");
        fs::write(&path, "# Before\n")?;
        let (mut harness, driver) = manual_browser(root.path())?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "guide.md".into())
        })?;
        markdown_action(&mut harness, &driver, |browser, context| {
            context.with_widget_mut(
                browser.nodes()?.markdown,
                |reader: &mut Markdown, context| reader.inspect_source(context),
            )
        })?;
        harness.script("canopy.assert(markdown.state().inspector ~= nil)")?;
        fs::write(
            &path,
            format!("# After\n{}", "retained row\n".repeat(24_000)),
        )?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.show_selected_view(context)
        })?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                assert!(!reader.inspector_open(), "the inspector goes");
                Ok(())
            })
        })?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert_eq!(browser.view(), "raw", "a partial document shows its text");
            assert_eq!(browser.view_pane, ViewPane::Text);
            assert!(browser.view_counts.is_some_and(|counts| counts.partial));
        });
        assert!(harness.tbuf().contains_text("# After"));
        Ok(())
    }

    #[test]
    fn leaving_markdown_closes_its_inspector_and_keeps_the_view_keys() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("guide.md"), "# Guide\n\nbody\n")?;
        fs::write(root.path().join("notes.txt"), "ordinary text\n")?;
        let (mut harness, driver) = manual_browser(root.path())?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "guide.md".into())?;
            browser.focus_view(context)
        })?;
        markdown_action(&mut harness, &driver, |browser, context| {
            context.with_widget_mut(
                browser.nodes()?.markdown,
                |reader: &mut Markdown, context| reader.inspect_source(context),
            )
        })?;
        harness.script("canopy.assert(markdown.state().inspector ~= nil)")?;
        let inspector = harness.find_nodes("**/markdown_inspector")?[0];
        let (region, inspector) =
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                Ok((
                    context
                        .view_of(browser.nodes()?.region)
                        .expect("a view")
                        .outer,
                    context.view_of(inspector).expect("a view").outer,
                ))
            })?;
        let right = |rect: canopy::geom::RectI32| i64::from(rect.tl.x) + i64::from(rect.w);
        assert!(
            inspector.tl.x >= region.tl.x && right(inspector) <= right(region),
            "the inspector lies within the view: {inspector:?} in {region:?}"
        );
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "notes.txt".into())
        })?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            context.with_widget(browser.nodes()?.markdown, |reader: &Markdown| {
                assert!(!reader.inspector_open(), "the inspector closes");
                Ok(())
            })?;
            assert!(browser.view_focused(context), "the view keeps the keys");
            Ok(())
        })?;
        assert_eq!(harness.find_nodes("**/markdown_inspector")?, []);
        assert!(harness.tbuf().contains_text("ordinary text"));
        Ok(())
    }

    #[test]
    fn an_inspector_that_closes_with_its_note_returns_the_keys_to_their_side() -> anyhow::Result<()>
    {
        // The side that has the keys as the inspector opens over it.
        type Keys = fn(&mut FileSelect, &mut dyn Context) -> Result<()>;
        let sides: [(&str, Keys); 3] = [
            ("the listing", FileSelect::exit_view),
            ("the view", FileSelect::focus_view),
            ("the search field", FileSelect::open_search),
        ];
        for (label, give_keys) in sides {
            let root = tempdir()?;
            fs::write(root.path().join("guide.md"), "# Guide\n\nbody\n")?;
            fs::write(root.path().join("notes.txt"), "ordinary text\n")?;
            let (mut harness, driver) = manual_browser(root.path())?;
            markdown_action(&mut harness, &driver, |browser, context| {
                browser.select_named(context, "guide.md".into())
            })?;
            markdown_action(&mut harness, &driver, give_keys)?;
            let (keyed, reads) =
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    let reader = browser.nodes()?.markdown;
                    Ok((context.focused_node(), context.is_on_focus_path(reader)))
                })?;
            markdown_action(&mut harness, &driver, |browser, context| {
                context.with_widget_mut(
                    browser.nodes()?.markdown,
                    |reader: &mut Markdown, context| reader.inspect_source(context),
                )
            })?;
            markdown_action(&mut harness, &driver, |browser, context| {
                browser.select_named(context, "notes.txt".into())
            })?;
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                let nodes = browser.nodes()?;
                context.with_widget(nodes.markdown, |reader: &Markdown| {
                    assert!(!reader.inspector_open(), "the inspector closes");
                    Ok(())
                })?;
                // The reader that had the keys of the view gives them to the
                // region, where the text shows.
                let expected = if reads { Some(nodes.region) } else { keyed };
                assert_eq!(context.focused_node(), expected, "{label} keeps the keys");
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn markdown_source_and_its_inspector_take_the_focus_ground() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("guide.md"), "# Guide\n\nsource body\n")?;
        let (mut harness, driver) = manual_browser(root.path())?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "guide.md".into())?;
            browser.focus_view(context)
        })?;
        let ground = |harness: &Harness| colors_of(harness, "source body").map(|colors| colors.1);
        let focus = Some(themes::default_dark().focus_bg());
        assert_eq!(ground(&harness), focus, "the rendered reader");

        // The inspector shows the source in an editor, which paints a ground
        // of its own.
        markdown_action(&mut harness, &driver, |browser, context| {
            context.with_widget_mut(
                browser.nodes()?.markdown,
                |reader: &mut Markdown, context| reader.inspect_source(context),
            )
        })?;
        harness.script("canopy.assert(markdown.state().inspector_ready)")?;
        harness.render()?;
        assert_eq!(ground(&harness), focus, "the source inspector");

        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            context.with_widget_mut(
                browser.nodes()?.markdown,
                |reader: &mut Markdown, context| reader.dismiss_inspector(context),
            )
        })?;
        markdown_action(&mut harness, &driver, |browser, context| {
            prefer(browser, context, View::Raw)
        })?;
        harness.render()?;
        assert_eq!(ground(&harness), focus, "the raw view");
        Ok(())
    }

    #[test]
    fn markdown_search_reveals_its_first_match_once_it_publishes() -> anyhow::Result<()> {
        // The rendered reader's own reveal; the raw view is the text pane,
        // whose search jumps as the text view's does.
        {
            let root = tempdir()?;
            fs::write(
                root.path().join("guide.md"),
                format!(
                    "{}needle here\n\n{}",
                    "before\n\n".repeat(50),
                    "after\n\n".repeat(50)
                ),
            )?;
            let (mut harness, driver) = manual_browser(root.path())?;
            markdown_action(&mut harness, &driver, |browser, context| {
                browser.select_named(context, "guide.md".into())
            })?;
            // Publish a selected grep result directly; worker discovery is
            // covered by find's tests, and the reader uses the manual queue.
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.start_grep(context)?;
                let find = browser.find.as_mut().expect("grep is open");
                find.pattern = "needle".into();
                find.listing = (*browser.directory).clone();
                find.selected = Some(0);
                browser.search.set_query("needle");
                browser.show_selected_view(context)
            })?;
            settle_markdown(&mut harness, &driver)?;
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                assert_eq!(browser.search_matches(context)?, 1);
                assert_eq!(browser.search_position(context)?, 1);
                assert!(
                    browser.view_offset(context) > 0,
                    "the reader reveals the result"
                );
                browser.view_top(context)
            })?;
            settle_markdown(&mut harness, &driver)?;
            assert_eq!(view_offset(&mut harness), 0, "the reveal runs only once");
            markdown_action(&mut harness, &driver, |browser, context| {
                browser.search_view(context, "needle".into())
            })?;
            assert!(
                view_offset(&mut harness) > 0,
                "an explicit search reveals its first match, as the raw view's does"
            );
        }
        Ok(())
    }

    #[test]
    fn escape_ends_the_reader_selection_before_the_search() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("guide.md"), "needle here\n\nmore text\n")?;
        let (mut harness, driver) = manual_browser(root.path())?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "guide.md".into())?;
            browser.focus_view(context)
        })?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.search_view(context, "needle".into())
        })?;
        markdown_action(&mut harness, &driver, |browser, context| {
            context.with_widget_mut(
                browser.nodes()?.markdown,
                |reader: &mut Markdown, context| reader.select_text(context),
            )
        })?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.cancel(context)
        })?;
        harness.with_root_widget(|browser: &mut FileSelect| {
            assert!(
                !browser.search.is_empty(),
                "the Esc that ends the selection keeps the search"
            );
        });
        // The reader ends its cursors one Esc at a time, and the Esc after
        // the last of them clears the search.
        let mut pressed = 0;
        while harness.with_root_widget(|browser: &mut FileSelect| !browser.search.is_empty()) {
            pressed += 1;
            assert!(pressed <= 4, "an Esc that ends nothing clears the search");
            markdown_action(&mut harness, &driver, |browser, context| {
                browser.cancel(context)
            })?;
        }
        Ok(())
    }

    #[test]
    fn a_held_search_reads_alike_when_markdown_turns_pretty() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(
            root.path().join("guide.md"),
            format!("{}needle here\n\nneedle there\n", "before\n\n".repeat(50)),
        )?;
        let (mut harness, driver) = manual_browser(root.path())?;
        markdown_action(&mut harness, &driver, |browser, context| {
            prefer(browser, context, View::Raw)?;
            browser.select_named(context, "guide.md".into())?;
            browser.search_view(context, "needle".into())
        })?;
        harness.render()?;
        assert!(
            search_row(&harness).contains("1 of 2"),
            "{}",
            search_row(&harness)
        );
        let raw = view_offset(&mut harness);
        assert!(raw > 0, "the raw view reveals the first match");
        // The pretty view gives no count until its matches publish.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.pick_view(context, Some("pretty".into()))
        })?;
        harness.render()?;
        assert!(!search_row(&harness).contains("no matches"));
        settle_markdown(&mut harness, &driver)?;
        harness.render()?;
        assert!(
            search_row(&harness).contains("1 of 2"),
            "{}",
            search_row(&harness)
        );
        assert!(
            view_offset(&mut harness) > 0,
            "the pretty view reveals it too"
        );
        Ok(())
    }

    #[test]
    fn a_pretty_search_status_reaches_the_bar_without_a_poll_timer() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(
            root.path().join("guide.md"),
            "# Guide\n\n```rust\nfn main() {}\n```\n\nText.\n",
        )?;
        let (executor, driver) =
            canopy_markdown::executor::MarkdownExecutor::manual(ExecutorOptions::default());
        let browser = FileSelect::new(root.path())?.with_markdown_executor(executor);
        // A manual clock fires no timer, so only wakes poll the browser.
        let mut harness = Harness::builder(browser)
            .register::<FileSelect>()
            .clock(Arc::new(canopy::testing::ManualClock::new()))
            .size(100, 20)
            .build()?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.select_named(context, "guide.md".into())
        })?;
        markdown_action(&mut harness, &driver, |browser, context| {
            prefer(browser, context, View::Raw)?;
            browser.search_view(context, "```".into())
        })?;
        harness.render()?;
        assert!(search_row(&harness).contains("1 of 2"));
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            prefer(browser, context, View::Pretty)
        })?;
        harness
            .wait_until(Duration::from_secs(2), |harness| {
                driver.run_until_idle();
                harness.render()?;
                Ok(search_row(harness).contains("no matches"))
            })
            .map_err(|error| anyhow::anyhow!("{error}: {:?}", search_row(&harness)))?;
        Ok(())
    }

    #[test]
    fn markdown_reload_replaces_document_while_holding_query_and_view_choice() -> anyhow::Result<()>
    {
        let root = tempdir()?;
        let path = root.path().join("guide.md");
        fs::write(&path, "# old\n".repeat(100))?;
        let (mut harness, driver) = manual_browser(root.path())?;
        markdown_action(&mut harness, &driver, |browser, context| {
            prefer(browser, context, View::Raw)?;
            browser.select_named(context, "guide.md".into())
        })?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.search_view(context, "new".into())
        })?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.scroll_view(context, 40)
        })?;
        assert!(view_offset(&mut harness) > 0);
        fs::write(&path, "# new\n")?;
        markdown_action(&mut harness, &driver, |browser, context| {
            browser.show_selected_view(context)
        })?;
        harness.with_root_widget_context(
            |browser: &mut FileSelect, context: &mut dyn Context| {
                assert_eq!(browser.view(), "raw");
                assert_eq!(browser.search_matches(context)?, 1);
                Ok(())
            },
        )?;
        assert_eq!(
            view_offset(&mut harness),
            0,
            "replacement starts a new document position"
        );
        Ok(())
    }

    #[test]
    fn an_image_selection_replaces_the_text_view() -> anyhow::Result<()> {
        let mut harness = browser(test_tree(), 60, 12)?;
        harness.render()?;

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "swatch.png".into())
        })?;
        wait_for_view(&mut harness)?;
        assert!(shows_swatch(&harness), "the image renders");
        assert_eq!(
            harness.with_root_widget(|selector: &mut FileSelect| selector.view_syntax()),
            "",
            "an image has no syntax"
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "sample.rs".into())
        })?;
        harness.render()?;
        let screen = harness.tbuf().lines().join("\n");
        assert!(
            !screen.contains('\u{2580}'),
            "the image pane gives way to text"
        );
        assert!(screen.contains("fn main"), "the text view returns");
        Ok(())
    }
    /// Build a browser with a long text file selected.
    fn focus_site() -> anyhow::Result<(tempfile::TempDir, Harness)> {
        let root = tempdir()?;
        let mut long = String::new();
        for line in 0..60 {
            writeln!(long, "line {line:03}")?;
        }
        fs::write(root.path().join("long.txt"), &long)?;
        fs::write(root.path().join("notes.txt"), "note\n")?;
        let mut harness = browser(root.path(), 60, 12)?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "long.txt".into())
        })?;
        harness.render()?;
        Ok((root, harness))
    }

    /// Return the focused node.
    fn focused(harness: &Harness) -> Option<NodeId> {
        harness.canopy.with_root_view(|view| view.focused_node())
    }

    /// Return the browser's panes.
    fn panes(harness: &mut Harness) -> Nodes {
        harness.with_root_widget(|selector: &mut FileSelect| selector.nodes.expect("mounted"))
    }

    #[test]
    fn a_pane_swap_under_the_search_field_returns_focus_to_its_origin() -> anyhow::Result<()> {
        let (root, mut harness) = focus_site()?;
        fs::copy(
            test_tree().join("swatch.png"),
            root.path().join("swatch.png"),
        )?;
        let nodes = panes(&mut harness);
        for (origin, give) in [(nodes.region, true), (nodes.root, false)] {
            harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                selector.refresh(context)?;
                selector.select_named(context, "long.txt".into())?;
                if give {
                    selector.focus_view(context)?;
                }
                selector.start_search(context)
            })?;
            harness.render()?;
            assert_eq!(focused(&harness), Some(nodes.search_field));

            // An image has nothing to search, so the swap holds the search.
            harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                selector.select_named(context, "swatch.png".into())
            })?;
            harness.render()?;
            assert_eq!(
                focused(&harness),
                Some(origin),
                "focus goes back where the search opened"
            );
            harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                selector.exit_view(context)
            })?;
        }
        Ok(())
    }

    #[test]
    fn a_held_search_returns_with_its_query_and_a_hold_without_origin_keeps_focus()
    -> anyhow::Result<()> {
        use crate::search::Bar;

        let (root, mut harness) = focus_site()?;
        fs::copy(
            test_tree().join("swatch.png"),
            root.path().join("swatch.png"),
        )?;
        let nodes = panes(&mut harness);
        let bar = |harness: &mut Harness| {
            harness.with_root_widget(|browser: &mut FileSelect| browser.search.bar())
        };
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.refresh(context)?;
            browser.select_named(context, "long.txt".into())?;
            browser.focus_view(context)?;
            browser.start_search(context)?;
            browser.set_search(context, "line 01".into())
        })?;
        assert!(matches!(bar(&mut harness), Bar::Open { origin: Some(_) }));

        // Hold, then return: the image holds the query, and the text takes
        // it up again.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "swatch.png".into())
        })?;
        harness.render()?;
        assert_eq!(bar(&mut harness), Bar::Closed);
        assert_eq!(focused(&harness), Some(nodes.region), "focus goes back");
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "long.txt".into())
        })?;
        assert_eq!(bar(&mut harness), Bar::Closed);
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.search.query().to_owned()),
            "line 01"
        );

        // A hold with the origin gone leaves focus where it is.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.start_search(context)?;
            browser.close_search_bar(context)?;
            browser.exit_view(context)
        })?;
        harness.render()?;
        let before = focused(&harness);
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "swatch.png".into())
        })?;
        harness.render()?;
        assert_eq!(bar(&mut harness), Bar::Closed);
        assert_eq!(focused(&harness), before);
        Ok(())
    }

    #[test]
    fn focus_behind_the_view_alone_keeps_one_pane() -> anyhow::Result<()> {
        let (_root, mut harness) = focus_site()?;
        let nodes = panes(&mut harness);
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.enter_view(context)
        })?;
        harness.render()?;
        assert_eq!(focused(&harness), Some(nodes.region));

        // A screen with no rows gives no node a view, so focus repair takes
        // focus off the region, and the first render back gives it to the
        // browser root behind the view.
        harness.canopy.set_screen_size(Size::new(60, 0))?;
        harness.render()?;
        harness.canopy.set_screen_size(Size::new(60, 12))?;
        harness.render()?;
        assert_eq!(focused(&harness), Some(nodes.root));
        harness.key('x')?;
        assert_eq!(
            harness.with_root_widget(|selector: &mut FileSelect| selector.panes()),
            1,
            "a key that the root sees keeps the layout"
        );
        Ok(())
    }

    #[test]
    fn the_view_takes_focus_before_the_first_render() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("notes.txt"), "note\n")?;
        let mut harness = browser(root.path(), 60, 12)?;
        let nodes = panes(&mut harness);
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.focus_view(context)
        })?;
        harness.render()?;
        assert_eq!(focused(&harness), Some(nodes.region));
        assert!(
            harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                Ok(selector.view_focused(context))
            })?,
            "the view has the keys"
        );
        Ok(())
    }

    #[test]
    fn image_resize_reuses_pixels_and_load_failures_clear_the_pane() -> anyhow::Result<()> {
        let directory = tempdir()?;
        let image_path = directory.path().join("image.png");
        fs::copy(test_tree().join("swatch.png"), &image_path)?;
        fs::write(directory.path().join("invalid.png"), "not an image")?;
        let mut harness = browser(directory.path(), 60, 12)?;
        wait_for_view(&mut harness)?;
        assert!(shows_swatch(&harness));

        // Resizing must use the retained thumbnail rather than reopen the file.
        fs::remove_file(&image_path)?;
        for size in [Size::new(120, 30), Size::new(40, 8)] {
            harness.canopy.set_screen_size(size)?;
            harness.render()?;
            assert!(shows_swatch(&harness), "{size:?}");
        }

        harness.canopy.set_screen_size(Size::new(120, 30))?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "invalid.png".into())
        })?;
        wait_for_view(&mut harness)?;
        assert!(
            !shows_swatch(&harness),
            "failed views must not show stale pixels"
        );
        assert!(harness.buf().screen_text().contains("image unavailable"));

        // The watch can have dropped the entry from the listing by now, so
        // the test waits until it lists the file again.
        fs::copy(test_tree().join("swatch.png"), &image_path)?;
        harness.wait_until(Duration::from_secs(5), |harness| {
            Ok(harness
                .with_root_widget_context(|selector: &mut FileSelect, context| {
                    selector.select_named(context, "image.png".into())
                })
                .is_ok())
        })?;
        wait_for_view(&mut harness)?;
        assert!(shows_swatch(&harness));
        Ok(())
    }
    #[test]
    fn the_view_alone_hides_the_columns_until_the_layout_changes() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("zebra.txt"), "hello world\n")?;
        let mut harness = crate::test_support::glyph_browser(root.path(), 60, 10)?;
        harness.render()?;

        let beside_columns = column_of(&harness, "hello world").expect("the view renders");
        assert!(
            beside_columns > 0,
            "the view starts beside the columns, got {beside_columns}"
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.enter_view(context)
        })?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget(|selector: &mut FileSelect| selector.panes()),
            1
        );
        assert_eq!(
            column_of(&harness, "hello world"),
            Some(1),
            "the view fills the browser inside its box"
        );
        let lines = harness.tbuf().lines();
        assert!(
            lines[0].contains("zebra.txt"),
            "the header names the viewed file, got {:?}",
            lines[0]
        );
        assert!(
            !lines[lines.len() - 1].contains("help"),
            "the footer has no shortcut hints, got {:?}",
            lines[lines.len() - 1]
        );

        // The view keeps the keys and stays alone.
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.exit_view(context)
        })?;
        harness.render()?;
        assert_eq!(column_of(&harness, "hello world"), Some(1));

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.set_panes(context, 3)
        })?;
        harness.render()?;
        assert_eq!(
            column_of(&harness, "hello world"),
            Some(beside_columns),
            "three panes restore the columns"
        );
        Ok(())
    }
    #[test]
    fn the_jump_ranks_the_listing_and_enter_opens_the_match() -> anyhow::Result<()> {
        let root = tempdir()?;
        for name in ["Alpha.txt", "gamma.rs", "notes.md"] {
            fs::write(root.path().join(name), "text\n")?;
        }
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;
        let selected = |harness: &mut Harness| {
            harness.with_root_widget(|selector: &mut FileSelect| selector.selected_name())
        };
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "gamma.rs".into())?;
            selector.start_jump(context)
        })?;
        assert_eq!(
            harness.with_root_widget(|selector: &mut FileSelect| selector.find_mode()),
            Some(FindMode::Jump)
        );
        harness.render()?;
        assert!(
            harness.tbuf().contains_text("go:") && harness.tbuf().contains_text("gamma.rs"),
            "the field opens above the whole listing"
        );

        // Fuzzy matching ignores case, and the best match leads.
        type_text(&mut harness, "A")?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("Alpha.txt"));
        assert!(
            !harness.tbuf().contains_text("notes.md"),
            "non-matching entries drop"
        );
        assert_eq!(selected(&mut harness), "Alpha.txt");

        type_text(&mut harness, "zz")?;
        harness.render()?;
        assert_eq!(selected(&mut harness), "");
        assert!(harness.tbuf().contains_text("<no matches>"));

        // Enter takes the match, restores the listing, and gives the file's
        // view the keys.
        harness.key(KeyCode::Backspace)?;
        harness.key(KeyCode::Backspace)?;
        harness.render()?;
        assert_eq!(selected(&mut harness), "Alpha.txt");
        harness.key(KeyCode::Enter)?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget(|selector: &mut FileSelect| selector.find_mode()),
            None
        );
        assert_eq!(selected(&mut harness), "Alpha.txt");
        let expected_directory = fs::canonicalize(root.path())?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            assert_eq!(selector.current_dir(), expected_directory);
            assert!(selector.view_focused(context));
            assert_ne!(selector.panes(), 1);
            Ok(())
        })?;
        assert!(
            harness.tbuf().contains_text("notes.md"),
            "every entry returns"
        );
        Ok(())
    }

    #[test]
    fn enter_from_jump_results_enters_a_directory() -> anyhow::Result<()> {
        let root = tempdir()?;
        let nested = root.path().join("nested");
        fs::create_dir(&nested)?;
        fs::write(nested.join("file.txt"), "text\n")?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.start_jump(context)
        })?;
        type_text(&mut harness, "nest")?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.find_results(context)
        })?;
        harness.key(KeyCode::Enter)?;
        harness.render()?;
        let expected_directory = fs::canonicalize(&nested)?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            assert_eq!(selector.find_mode(), None);
            assert_eq!(selector.current_dir(), expected_directory);
            assert_eq!(selector.selected_name(), "file.txt");
            assert!(!selector.view_focused(context));
            assert!(context.is_focused());
            Ok(())
        })?;
        Ok(())
    }
    #[test]
    fn escape_cancels_a_jump_and_restores_the_selection() -> anyhow::Result<()> {
        let mut harness = browser(test_tree(), 60, 10)?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "notes.txt".into())?;
            selector.start_jump(context)
        })?;
        type_text(&mut harness, "config")?;
        assert_eq!(
            harness.with_root_widget(|selector: &mut FileSelect| selector.selected_name()),
            "config.luau"
        );
        let taken = harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            Ok(selector.accepts_key(KeyCode::PageDown.into(), context))
        })?;
        assert!(!taken, "paging keys reach the bindings");

        harness.key(KeyCode::Esc)?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget(|selector: &mut FileSelect| selector.find_mode()),
            None
        );
        assert_eq!(
            harness.with_root_widget(|selector: &mut FileSelect| selector.selected_name()),
            "notes.txt",
            "escape restores the pre-jump selection"
        );
        Ok(())
    }
    #[test]
    fn the_view_search_highlights_and_moves_between_matches() -> anyhow::Result<()> {
        let root = tempdir()?;
        let mut long = String::new();
        for line in 1..=100 {
            if line % 30 == 0 {
                writeln!(long, "Needle {line}")?;
            } else {
                writeln!(long, "line {line}")?;
            }
        }
        fs::write(root.path().join("long.txt"), &long)?;
        fs::write(root.path().join("other.txt"), "needle\n")?;
        let mut harness = browser(root.path(), 60, 12)?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.enter_view(context)?;
            selector.start_search(context)
        })?;
        harness.render()?;

        type_text(&mut harness, "(?i)needle")?;
        harness.render()?;
        let status = |harness: &mut Harness| -> anyhow::Result<_> {
            let matches =
                harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                    selector.search_matches(context)
                })?;
            Ok((matches, view_offset(harness)))
        };
        let (matches, offset) = status(&mut harness)?;
        assert_eq!(matches, 3, "a lowercase query ignores case");
        assert!(offset > 0, "the view scrolls to the first match");
        assert!(
            search_row(&harness).contains("1 of 3"),
            "got {:?}",
            search_row(&harness)
        );
        let highlight = color_of(&harness, "Needle 30");

        harness.key(KeyCode::Enter)?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.search_next(context, 1)
        })?;
        harness.render()?;
        assert!(
            search_row(&harness).contains("2 of 3"),
            "got {:?}",
            search_row(&harness)
        );
        assert!(
            status(&mut harness)?.1 > offset,
            "the next match scrolls further"
        );
        assert_ne!(
            color_of(&harness, "line 61"),
            highlight,
            "only matches are highlighted"
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.exit_view(context)
        })?;
        assert_eq!(
            status(&mut harness)?.0,
            3,
            "leaving the view keeps the search"
        );
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.clear_search(context)
        })?;
        assert_eq!(status(&mut harness)?.0, 0, "only a cancel drops the search");
        Ok(())
    }
    #[test]
    fn the_search_bar_opens_above_the_view_pane() -> anyhow::Result<()> {
        let root = tempdir()?;
        let mut long = String::new();
        for line in 1..=100 {
            if line % 30 == 0 {
                writeln!(long, "Needle {line}")?;
            } else {
                writeln!(long, "line {line}")?;
            }
        }
        fs::write(root.path().join("long.txt"), &long)?;
        let mut harness = crate::test_support::glyph_browser(root.path(), 60, 12)?;
        harness.render()?;

        // The bar belongs to the view pane, so it takes that pane's top
        // row beside the listing rows instead of the footer.
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.start_search(context)
        })?;
        type_text(&mut harness, "(?i)needle")?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget(|selector: &mut FileSelect| selector.prompt()),
            "search"
        );
        assert_eq!(
            harness.with_root_widget_context(
                |selector: &mut FileSelect, context| selector.search_matches(context)
            )?,
            3
        );
        let bar = harness
            .tbuf()
            .lines()
            .iter()
            .position(|line| line.contains("/ (?i)needle"))
            .expect("the bar shows its query");
        assert_eq!(bar, 2, "the bar takes the view's top row");
        assert!(
            search_row(&harness).contains("1 of 3"),
            "the bar counts the matches, got {:?}",
            search_row(&harness)
        );

        // Enter keeps the query and the highlights, and gives the keys back.
        harness.key(KeyCode::Enter)?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget(|selector: &mut FileSelect| selector.prompt()),
            ""
        );
        assert_eq!(
            harness.with_root_widget_context(
                |selector: &mut FileSelect, context| selector.search_matches(context)
            )?,
            3,
            "the highlights stay"
        );

        // Cancel drops the query and closes the bar.
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.cancel(context)
        })?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget_context(
                |selector: &mut FileSelect, context| selector.search_matches(context)
            )?,
            0
        );
        assert!(
            !harness.tbuf().contains_text("/ (?i)needle"),
            "the bar closes with the search"
        );
        Ok(())
    }
    #[test]
    fn a_new_search_starts_empty() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("long.txt"), "Needle 1\nline 2\nneedle 3\n")?;
        let mut harness = browser(root.path(), 60, 12)?;
        harness.render()?;
        let matches = |harness: &mut Harness| {
            harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                selector.search_matches(context)
            })
        };
        let start = |harness: &mut Harness| {
            harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                selector.start_search(context)
            })
        };

        start(&mut harness)?;
        type_text(&mut harness, "needle")?;
        harness.key(KeyCode::Enter)?;
        harness.render()?;
        assert_eq!(matches(&mut harness)?, 2, "enter keeps the search");

        // Opening the bar again drops the held query and its highlights.
        start(&mut harness)?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget(|selector: &mut FileSelect| selector.prompt()),
            "search"
        );
        let row = search_row(&harness);
        assert!(
            !row.contains("needle"),
            "the field starts empty, got {row:?}"
        );
        assert_eq!(matches(&mut harness)?, 0, "the old highlights go");

        // A search still open keeps its text.
        type_text(&mut harness, "line")?;
        start(&mut harness)?;
        harness.render()?;
        assert!(search_row(&harness).contains("/ line"));
        assert_eq!(matches(&mut harness)?, 1);
        Ok(())
    }
    #[test]
    fn an_empty_search_bar_closes_when_the_view_leaves_text() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("one.txt"), "needle\n")?;
        fs::create_dir(root.path().join("dir"))?;
        let mut harness = browser(root.path(), 60, 12)?;
        harness.render()?;

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "one.txt".into())?;
            selector.start_search(context)
        })?;
        harness.render()?;
        assert!(
            harness.tbuf().contains_text(" / "),
            "the bar opens with the search"
        );

        // A directory view gives up the empty search, and returning to a
        // text file must not bring the bar back.
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "dir".into())
        })?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "one.txt".into())
        })?;
        harness.render()?;
        assert!(
            !harness.tbuf().contains_text(" / "),
            "an empty bar closes with the search"
        );
        Ok(())
    }
    #[test]
    fn a_view_search_follows_the_selection() -> anyhow::Result<()> {
        let root = tempdir()?;
        let mut long = String::new();
        for line in 1..=30 {
            if line % 10 == 0 {
                writeln!(long, "needle {line}")?;
            } else {
                writeln!(long, "line {line}")?;
            }
        }
        fs::write(root.path().join("long.txt"), &long)?;
        fs::write(root.path().join("one.txt"), "a needle here\n")?;
        fs::write(root.path().join("plain.txt"), "nothing\n")?;
        let mut harness = browser(root.path(), 60, 12)?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "long.txt".into())?;
            selector.start_search(context)
        })?;
        type_text(&mut harness, "needle")?;
        harness.key(KeyCode::Enter)?;
        harness.render()?;
        let matches = |harness: &mut Harness| {
            harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                selector.search_matches(context)
            })
        };
        assert_eq!(matches(&mut harness)?, 3);

        // The query follows the selection and re-runs on each new view.
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "one.txt".into())
        })?;
        harness.render()?;
        assert_eq!(
            matches(&mut harness)?,
            1,
            "the held query re-runs on the new file"
        );
        assert!(
            harness.tbuf().contains_text("/ needle"),
            "the bar keeps the query"
        );
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "plain.txt".into())
        })?;
        harness.render()?;
        assert_eq!(matches(&mut harness)?, 0);
        assert!(
            search_row(&harness).contains("no matches"),
            "the bar reports the new file, got {:?}",
            search_row(&harness)
        );

        // Only a cancel drops it.
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.cancel(context)
        })?;
        harness.render()?;
        assert_eq!(matches(&mut harness)?, 0);
        assert!(
            !harness.tbuf().contains_text("/ needle"),
            "the bar closes on cancel"
        );
        Ok(())
    }

    #[test]
    fn an_invalid_search_regex_reports_itself() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("notes.txt"), "needle\n")?;
        let mut harness = browser(root.path(), 60, 12)?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.start_search(context)
        })?;
        type_text(&mut harness, "(")?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget_context(
                |selector: &mut FileSelect, context| selector.search_matches(context)
            )?,
            0
        );
        assert!(
            search_row(&harness).contains("unclosed group"),
            "an invalid expression reports itself, got {:?}",
            search_row(&harness)
        );
        let field = harness.with_root_widget(|selector: &mut FileSelect| {
            selector.nodes.map(|nodes| nodes.search_field)
        });
        let field = field.expect("mounted");
        let invalid = |harness: &mut Harness| {
            harness.with_widget(field, |input: &mut Input| input.is_invalid())
        };
        assert!(invalid(&mut harness), "the field marks the expression");

        // A valid expression highlights and counts again.
        harness.key(KeyCode::Backspace)?;
        type_text(&mut harness, "needl")?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget_context(
                |selector: &mut FileSelect, context| selector.search_matches(context)
            )?,
            1
        );
        assert!(!invalid(&mut harness), "a valid expression clears the mark");
        assert!(
            search_row(&harness).contains("1 of 1"),
            "got {:?}",
            search_row(&harness)
        );
        Ok(())
    }

    #[test]
    fn ctrl_x_clears_the_search_field_in_place() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("notes.txt"), "needle\n")?;
        let mut harness = Harness::builder(FileSelect::new(root.path())?)
            .register::<FileSelect>()
            .size(60, 12)
            .script(
                "clear",
                r#"canopy.bind({key = "ctrl-x", description = "Clear", action = "canopy.clear"})"#,
            )
            .build()?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.start_search(context)
        })?;
        type_text(&mut harness, "needle")?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget_context(
                |selector: &mut FileSelect, context| selector.search_matches(context)
            )?,
            1
        );

        harness.key(Key::parse_spec("ctrl-x")?)?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget_context(
                |selector: &mut FileSelect, context| selector.search_matches(context)
            )?,
            0,
            "ctrl-x empties the field"
        );
        assert_eq!(
            harness.with_root_widget(|selector: &mut FileSelect| selector.prompt()),
            "search",
            "the field stays open"
        );
        assert!(
            harness.tbuf().contains_text("/ "),
            "the bar shows its empty value"
        );
        Ok(())
    }

    #[test]
    fn pan_view_moves_through_text_one_line_at_a_time() -> anyhow::Result<()> {
        let root = tempdir()?;
        let mut long = String::new();
        for line in 1..=100 {
            writeln!(long, "line {line}")?;
        }
        fs::write(root.path().join("long.txt"), &long)?;
        let mut harness = browser(root.path(), 60, 12)?;
        harness.render()?;

        let pan = |harness: &mut Harness, dir| -> anyhow::Result<usize> {
            harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                selector.pan_view(context, dir)
            })?;
            Ok(view_offset(harness))
        };

        assert_eq!(pan(&mut harness, ScrollDirection::Down)?, 1);
        assert_eq!(
            pan(&mut harness, ScrollDirection::Right)?,
            1,
            "soft-wrapped text has nothing to pan sideways to"
        );
        assert_eq!(pan(&mut harness, ScrollDirection::Up)?, 0);
        Ok(())
    }

    #[test]
    fn left_and_right_leave_sideways_scrolling_to_pan_view() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("wide.txt"), "word ".repeat(80))?;
        let mut harness = browser(root.path(), 60, 12)?;
        harness.render()?;
        // The text's column offset, and whether the view has the keys.
        let place = |harness: &mut Harness| -> anyhow::Result<(u32, bool)> {
            harness.render()?;
            Ok(
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    let column = context
                        .view_of(browser.nodes()?.view)
                        .map_or(0, |view| view.scroll.x);
                    Ok((column, browser.view_has_keys(context)))
                })?,
            )
        };
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.toggle_wrap(context)?;
            browser.focus_view(context)
        })?;
        assert_eq!(place(&mut harness)?, (0, true));

        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.forward_from_view(context)
        })?;
        assert_eq!(
            place(&mut harness)?,
            (0, true),
            "right at the end of the row leaves unwrapped text where it is"
        );

        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.pan_view(context, ScrollDirection::Right)
        })?;
        let (scrolled, _) = place(&mut harness)?;
        assert!(scrolled > 1, "a step sideways is a share of the width");

        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.back_from_view(context)
        })?;
        assert_eq!(
            place(&mut harness)?,
            (scrolled, false),
            "left leaves scrolled text for the listing"
        );

        // The step scrolls the view from the listing too.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.pan_view(context, ScrollDirection::Left)
        })?;
        assert_eq!(place(&mut harness)?, (0, false));
        Ok(())
    }

    #[test]
    fn view_top_jumps_a_text_view_to_its_first_row() -> anyhow::Result<()> {
        let root = tempdir()?;
        let mut long = String::new();
        for line in 1..=100 {
            writeln!(long, "line {line}")?;
        }
        fs::write(root.path().join("long.txt"), &long)?;
        fs::create_dir(root.path().join("sub"))?;
        let mut harness = browser(root.path(), 60, 12)?;
        harness.render()?;

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "long.txt".into())
        })?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.scroll_view(context, 30)
        })?;
        assert_eq!(view_offset(&mut harness), 30);
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.view_top(context)
        })?;
        assert_eq!(view_offset(&mut harness), 0);

        // On a directory it leaves the selection alone.
        let selected = harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "sub".into())?;
            selector.view_top(context)?;
            Ok(selector.selected_name())
        })?;
        assert_eq!(selected, "sub");
        Ok(())
    }

    #[test]
    fn page_view_moves_by_the_visible_height() -> anyhow::Result<()> {
        let root = tempdir()?;
        let mut long = String::new();
        for line in 1..=100 {
            writeln!(long, "line {line}")?;
        }
        fs::write(root.path().join("long.txt"), &long)?;

        // Thirteen rows less the header, the footer, and the frame's two rules
        // leave nine for the view, and a page keeps one row of overlap.
        let mut harness = crate::test_support::glyph_browser(root.path(), 60, 13)?;
        harness.render()?;

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.page_view(context, 1)
        })?;
        assert_eq!(view_offset(&mut harness), 8);

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.page_view(context, -1)
        })?;
        assert_eq!(view_offset(&mut harness), 0, "paging back reaches the top");
        Ok(())
    }

    #[test]
    fn the_view_scrollbar_tracks_the_scroll_position() -> anyhow::Result<()> {
        let root = tempdir()?;
        let mut long = String::new();
        for line in 1..=100 {
            writeln!(long, "line {line}")?;
        }
        fs::write(root.path().join("long.txt"), &long)?;
        fs::write(root.path().join("short.txt"), "one\ntwo\n")?;

        let mut harness = crate::test_support::glyph_browser(root.path(), 60, 10)?;
        harness.render()?;

        let top = scrollbar(&harness);
        assert!(
            top.starts_with(THUMB) && top.contains(TRACK),
            "a long file shows a thumb at the top of the track, got {top:?}"
        );

        // Scrolling needs a layout pass before the new content can move.
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.scroll_view(context, 60)
        })?;
        harness.render()?;
        let scrolled = scrollbar(&harness);
        assert!(
            !scrolled.starts_with(THUMB),
            "the thumb leaves the top once the view scrolls, got {scrolled:?}"
        );
        assert_eq!(
            scrolled.matches(THUMB).count(),
            top.matches(THUMB).count(),
            "the thumb keeps its length"
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "short.txt".into())
        })?;
        harness.render()?;
        assert!(
            !scrollbar(&harness).contains(THUMB),
            "a view that fits shows no scrollbar"
        );
        Ok(())
    }

    #[test]
    fn a_selected_source_file_is_syntax_highlighted() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(
            root.path().join("demo.rs"),
            "/* block\nstill comment */\nfn main() {}\n",
        )?;

        let selector = FileSelect::new(root.path())?;
        let mut harness = Harness::builder(selector)
            .register::<FileSelect>()
            .size(60, 10)
            .build()?;
        harness.render()?;

        let syntax = harness.with_root_widget(|fs: &mut FileSelect| fs.view_syntax());
        assert_eq!(syntax, "Rust");

        let opener = color_of(&harness, "/* block").expect("comment renders");
        let continued = color_of(&harness, "still comment").expect("continuation renders");
        let code = color_of(&harness, "fn main").expect("code renders");
        assert_eq!(
            opener, continued,
            "a block comment keeps its color on the next line"
        );
        assert_ne!(code, opener, "code is colored differently from comments");
        Ok(())
    }

    #[test]
    fn a_directory_view_is_not_highlighted() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("child"))?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;
        let syntax = harness.with_root_widget(|fs: &mut FileSelect| fs.view_syntax());
        assert_eq!(syntax, "", "a directory listing has no syntax");
        Ok(())
    }

    /// Build a browser whose view lists a directory with one marked file
    /// and one marked subdirectory.
    fn view_with_git_labels() -> anyhow::Result<Harness> {
        let root = tempdir()?;
        let browsed = root.path().join("browse");
        let child = browsed.join("child");
        fs::create_dir_all(child.join("sub"))?;
        fs::write(child.join("one.txt"), "hello")?;
        fs::write(child.join("two.txt"), "hi")?;
        let mut harness = browser(&browsed, 60, 10)?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "child".into())
        })?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_column(context, Column::Git, true)
        })?;
        let child = fs::canonicalize(&child)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_change_labels(
                context,
                BTreeMap::from([
                    (
                        child.join("one.txt"),
                        ChangeLabel {
                            added: 2,
                            removed: 1,
                            ..ChangeLabel::default()
                        },
                    ),
                    (child.join("sub"), ChangeLabel::files(3)),
                ]),
            )
        })?;
        harness.render()?;
        Ok(harness)
    }

    /// Return the row index of the line naming `name`.
    fn row_of(harness: &Harness, name: &str) -> anyhow::Result<u32> {
        let row = harness
            .tbuf()
            .lines()
            .iter()
            .position(|line| line.contains(name))
            .unwrap_or_else(|| panic!("no row names {name}"));
        Ok(u32::try_from(row)?)
    }
    #[test]
    fn a_directory_view_shows_the_metadata_columns() -> anyhow::Result<()> {
        let harness = view_with_git_labels()?;
        let lines = harness.tbuf().lines();
        let one = &lines[usize::try_from(row_of(&harness, "one.txt")?)?];
        assert!(
            one.trim_end_matches([' ', '\u{2502}'])
                .ends_with("one.txt   2/1"),
            "the view keeps the label beside the name: {one:?}"
        );
        let two = lines
            .iter()
            .find(|line| line.contains("two.txt"))
            .expect("the view lists two.txt");
        assert!(
            two.trim_end_matches([' ', '\u{2502}']).ends_with("two.txt"),
            "an unmarked view entry leaves the cell empty: {two:?}"
        );
        Ok(())
    }

    #[test]
    fn the_git_column_colors_lines_and_counts() -> anyhow::Result<()> {
        let harness = view_with_git_labels()?;
        let fg = |row: u32, needle: char| -> anyhow::Result<canopy::style::Color> {
            let x = (0..60u32)
                .find(|x| {
                    harness
                        .buf()
                        .get(Point { x: *x, y: row })
                        .is_some_and(|cell| cell.ch == needle)
                })
                .unwrap_or_else(|| panic!("no {needle:?} cell on row {row}"));
            Ok(harness
                .buf()
                .get(Point { x, y: row })
                .expect("the cell")
                .style
                .fg)
        };

        let one = row_of(&harness, "one.txt")?;
        assert_eq!(
            fg(one, '2')?,
            themes::default_dark().green,
            "the added count is green"
        );
        assert_eq!(
            fg(one, '1')?,
            themes::default_dark().red,
            "the removed count is red"
        );
        let sub = row_of(&harness, "sub/")?;
        assert_eq!(
            fg(sub, '3')?,
            themes::default_dark().cyan,
            "the count takes its own colour"
        );
        Ok(())
    }

    #[test]
    fn a_directory_view_is_colored_like_the_listings() -> anyhow::Result<()> {
        let root = tempdir()?;
        let browsed = root.path().join("browse");
        fs::create_dir_all(browsed.join("alpha").join("inner-a"))?;
        fs::create_dir(browsed.join("alpha").join("inner-b"))?;
        fs::create_dir(browsed.join("beta"))?;
        fs::write(browsed.join("gamma.txt"), "")?;
        let mut harness = browser(&browsed, 60, 10)?;
        harness.render()?;

        let colors = |text: &str| colors_of(&harness, text).expect("the entry renders");
        assert_ne!(
            colors("beta/").0,
            colors("gamma.txt").0,
            "directories have their own color"
        );
        assert_eq!(
            colors("inner-a/").0,
            colors("beta/").0,
            "the view colors a directory as the listings do"
        );
        assert_eq!(
            colors("inner-a/"),
            colors("inner-b/"),
            "the view highlights no row, not even the first"
        );
        assert_ne!(
            colors("inner-a/").1,
            colors("browse/").1,
            "the view's first row lacks the parent's highlight"
        );
        Ok(())
    }

    #[test]
    fn a_directory_view_scrolls_and_has_nothing_to_search() -> anyhow::Result<()> {
        let root = tempdir()?;
        let child = root.path().join("child");
        fs::create_dir(&child)?;
        for entry in 1..=30 {
            fs::write(child.join(format!("file-{entry:02}.txt")), "")?;
        }
        // Twelve rows less the header, the footer, and the frame's two rules
        // leave eight for the view.
        let mut harness = crate::test_support::glyph_browser(root.path(), 60, 12)?;
        harness.render()?;

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.scroll_view(context, 3)
        })?;
        assert_eq!(view_offset(&mut harness), 3);
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.page_view(context, 1)
        })?;
        assert_eq!(
            view_offset(&mut harness),
            10,
            "a page keeps one row of overlap"
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.start_search(context)
        })?;
        let prompt = harness.with_root_widget(|selector: &mut FileSelect| selector.prompt());
        assert_eq!(prompt, "", "a directory view has nothing to search");
        Ok(())
    }

    #[test]
    fn a_jump_with_no_matches_shows_the_placeholder() -> anyhow::Result<()> {
        let (_root, mut harness) = numbered_browser(100, 60, 12)?;
        let before = harness.with_root_widget(|selector: &mut FileSelect| selector.position());
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.set_jump(context, "zzz".into())
        })?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget(|selector: &mut FileSelect| selector.find_count()),
            0
        );
        assert!(harness.tbuf().contains_text("<no matches>"));
        harness.key(KeyCode::Enter)?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            assert_eq!(selector.find_mode(), None);
            assert_eq!(selector.position(), before);
            assert!(!selector.view_focused(context));
            assert!(context.is_focused());
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn the_view_offset_follows_the_wheel_the_divider_and_resizes() -> anyhow::Result<()> {
        use canopy::input::mouse::Action;
        let root = tempdir()?;
        let mut long = String::new();
        for line in 1..=100 {
            writeln!(long, "line {line}")?;
        }
        fs::write(root.path().join("long.txt"), &long)?;
        let mut harness = crate::test_support::glyph_browser(root.path(), 60, 13)?;
        harness.render()?;

        // The view spans columns 40 through 58, and its box's right side in
        // column 59 is its track, from row 2 below the frame's top rule.
        mouse_at(&mut harness, Action::ScrollDown, 50, 5)?;
        assert_eq!(view_offset(&mut harness), 3);

        mouse_at(&mut harness, Action::Down, 59, 2)?;
        mouse_at(&mut harness, Action::Drag, 59, 12)?;
        mouse_at(&mut harness, Action::Up, 59, 12)?;
        assert_eq!(
            view_offset(&mut harness),
            91,
            "a drag reaches the last line"
        );

        harness.canopy.set_screen_size(Size::new(60, 31))?;
        harness.render()?;
        assert_eq!(
            view_offset(&mut harness),
            73,
            "a taller view clamps the offset"
        );
        Ok(())
    }

    #[test]
    fn centered_mode_centers_the_text_as_one_left_justified_column() -> anyhow::Result<()> {
        // A directory of its own keeps the parent listing short, so both
        // dividers show on the first row.
        let root = tempdir()?;
        let browsed = root.path().join("browse");
        fs::create_dir(&browsed)?;
        // The file runs past the pane, so its scrollbar shows.
        let mut poem = "alpha\nthe widest line of all\nomega\n".to_string();
        for _ in 0..30 {
            poem.push_str("filler\n");
        }
        fs::write(browsed.join("poem.txt"), poem)?;
        let mut harness = crate::test_support::glyph_browser(&browsed, 100, 10)?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "poem.txt".into())
        })?;
        harness.render()?;
        let widths = column_widths(&harness);
        // The view lies between the second divider and the frame's right
        // side.
        let pane_start = usize::try_from(widths[0] + widths[1] + 3)?;
        let pane_end = pane_start + usize::try_from(widths[2])?;
        let widest = "the widest line of all";
        let at =
            |harness: &Harness, text: &str| column_of(harness, text).expect("the line renders");
        assert_eq!(
            at(&harness, widest),
            pane_start,
            "the text starts at the pane's edge"
        );
        assert!(
            scrollbar(&harness).contains(THUMB),
            "the long file shows a thumb"
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.toggle_centered(context)
        })?;
        harness.render()?;
        let left = at(&harness, widest) - pane_start;
        let right = pane_end - (at(&harness, widest) + widest.len());
        assert!(left > 0, "centering moves the text in from the edge");
        assert!(
            left.abs_diff(right) <= 1,
            "the column sits in the middle: {left} and {right}"
        );
        assert_eq!(
            at(&harness, "alpha"),
            at(&harness, widest),
            "the text stays left-justified in its column"
        );
        assert_eq!(at(&harness, "omega"), at(&harness, widest));
        assert!(
            scrollbar(&harness).contains(THUMB),
            "the scrollbar stays in centered mode, got {:?}",
            scrollbar(&harness)
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.toggle_centered(context)
        })?;
        harness.render()?;
        assert_eq!(
            at(&harness, widest),
            pane_start,
            "leaving centered mode fills the pane again"
        );
        Ok(())
    }

    #[test]
    fn centered_mode_reaches_each_frame_and_each_keeps_filling_the_region() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("poem.txt"), "alpha\n")?;
        let mut harness = browser(root.path(), 100, 10)?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "poem.txt".into())
        })?;
        harness.render()?;
        for centered in [true, false] {
            harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                selector.toggle_centered(context)
            })?;
            harness.render()?;
            harness.with_root_widget_context(|selector: &mut FileSelect, context| {
                let nodes = selector.nodes()?;
                for frame in [
                    nodes.view_frame,
                    nodes.markdown_frame,
                    nodes.image_frame,
                    nodes.attached,
                ] {
                    let layout = context.layout_of(frame).expect("the frame is in the tree");
                    assert_eq!(layout, Layout::fill().center_natural(centered));
                }
                let width = |node| context.view_of(node).map(|view| view.outer.w);
                assert_eq!(
                    width(nodes.view_frame),
                    width(nodes.region),
                    "the text frame fills the region"
                );
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn centered_mode_centers_the_directory_view() -> anyhow::Result<()> {
        let root = tempdir()?;
        let browsed = root.path().join("browse");
        let shown = browsed.join("shown");
        fs::create_dir_all(&shown)?;
        let widest = "the_widest_entry_of_all.txt";
        for name in ["a.txt", widest, "omega.txt"] {
            fs::write(shown.join(name), "text")?;
        }
        let mut harness = crate::test_support::glyph_browser(&browsed, 100, 10)?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.select_named(context, "shown".into())
        })?;
        harness.render()?;
        // The first and last columns of the view pane. The frame's right
        // side holds the view's scroll position, outside the pane.
        let pane = |harness: &Harness| {
            let widths = column_widths(harness).map(|width| width as usize);
            let start = widths[0] + widths[1] + 3;
            (start, start + widths[2] - 1)
        };
        let at =
            |harness: &Harness, text: &str| column_of(harness, text).expect("the entry renders");
        let (pane_start, pane_end) = pane(&harness);
        assert_eq!(
            at(&harness, widest),
            pane_start + 1,
            "the rows start at the pane's edge, after the lead column"
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.toggle_centered(context)
        })?;
        harness.render()?;
        let left = at(&harness, widest) - pane_start;
        let right = pane_end - (at(&harness, widest) + widest.len());
        assert!(left > 1, "centering moves the rows in from the edge");
        assert!(
            left.abs_diff(right) <= 1,
            "the column sits in the middle: {left} and {right}"
        );
        assert_eq!(
            at(&harness, "a.txt"),
            at(&harness, widest),
            "the rows stay left-justified in their column"
        );
        assert_eq!(at(&harness, "omega.txt"), at(&harness, widest));

        // A metadata column widens the block, which stays in the middle with
        // its cells beside the names. The column also widens the current
        // listing, which moves the pane.
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.set_column(context, Column::Size, true)
        })?;
        harness.render()?;
        let (pane_start, pane_end) = pane(&harness);
        let line = harness
            .tbuf()
            .lines()
            .into_iter()
            .find(|line| line.contains(widest))
            .expect("the widest row renders");
        // The box sides are not text.
        let last = line
            .chars()
            .enumerate()
            .filter(|(_, character)| !matches!(character, ' ' | '\u{2502}'))
            .map(|(column, _)| column)
            .last()
            .expect("the row has text");
        let left = at(&harness, widest) - pane_start - 1;
        let right = pane_end - last;
        assert!(last < pane_end, "the size cell sits beside the names");
        assert!(
            left.abs_diff(right) <= 1,
            "the block sits in the middle: {left} and {right}"
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.toggle_centered(context)
        })?;
        harness.render()?;
        assert_eq!(
            at(&harness, widest),
            pane_start + 1,
            "leaving centered mode fills the pane again"
        );
        Ok(())
    }

    #[test]
    fn the_clear_action_keeps_the_view_scrolled_where_it_was() -> anyhow::Result<()> {
        let root = tempdir()?;
        let mut long = String::new();
        for line in 1..=100 {
            writeln!(long, "line {line}")?;
        }
        fs::write(root.path().join("long.txt"), &long)?;
        let mut harness = Harness::builder(FileSelect::new(root.path())?)
            .register::<FileSelect>()
            .size(60, 12)
            .script(
                "clear",
                r#"canopy.bind({key = "ctrl-x", description = "Clear", action = "canopy.clear"})"#,
            )
            .build()?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.search_view(context, "line 5".into())
        })?;
        harness.render()?;
        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.scroll_view(context, 30)
        })?;
        let scrolled = view_offset(&mut harness);
        assert!(scrolled >= 30, "the view scrolls down, got {scrolled}");

        harness.key(Key::parse_spec("ctrl-x")?)?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget_context(
                |selector: &mut FileSelect, context| selector.search_matches(context)
            )?,
            0,
            "the clear action drops the search"
        );
        assert_eq!(
            view_offset(&mut harness),
            scrolled,
            "the view stays where it was scrolled"
        );
        Ok(())
    }

    #[test]
    fn the_clear_action_resets_order_and_columns() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("aaa.txt"), "x")?;
        fs::write(root.path().join("zzz.txt"), "x".repeat(64))?;
        let mut harness = Harness::builder(FileSelect::new(root.path())?)
            .register::<FileSelect>()
            .size(60, 10)
            .script(
                "clear",
                r#"canopy.bind({key = "ctrl-x", description = "Clear", action = "canopy.clear"})"#,
            )
            .build()?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_order(context, Order::Size)?;
            browser.select_named(context, "zzz.txt".into())
        })?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.columns()),
            "size"
        );

        harness.key(Key::parse_spec("ctrl-x")?)?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.order()),
            Order::Natural,
            "the clear action cancels the order"
        );
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.columns()),
            "",
            "the clear action hides the columns"
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_by(context, i32::MIN)
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "aaa.txt",
            "the listing returns to name order"
        );
        Ok(())
    }

    #[test]
    fn the_line_number_toggle_numbers_the_text_view() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("notes.txt"), "first line\nsecond line\n")?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "notes.txt".into())
        })?;
        harness.render()?;
        assert!(
            !harness.tbuf().contains_text("1 first line"),
            "line numbers start hidden"
        );
        assert!(!harness.with_root_widget(|browser: &mut FileSelect| browser.show_line_numbers()));

        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.toggle_line_numbers(context)
        })?;
        harness.render()?;
        assert!(
            harness.tbuf().contains_text("1 first line"),
            "the toggle numbers the view"
        );
        assert!(harness.with_root_widget(|browser: &mut FileSelect| browser.show_line_numbers()));

        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.toggle_line_numbers(context)
        })?;
        harness.render()?;
        assert!(
            !harness.tbuf().contains_text("1 first line"),
            "the toggle hides the numbers again"
        );
        Ok(())
    }
}
