//! A three-pane filesystem browser widget for Canopy.
//!
//! [`FileSelect`] shows the parent directory on the left, the current directory
//! in the centre, and a view of the selected entry on the right. A header
//! line shows the current path and a footer line shows host runs and status.
//!
//! [`FileSelect::preview_file`] embeds the same read-only viewer without
//! the filesystem controls. The host chooses the file and owns focus.
//!
//! Ordinary text appears in a read-only
//! [`Editor`](canopy_widgets::Editor). Markdown uses the shared
//! terminal reader with Rendered and exact Source presentations. A selected
//! directory appears in a third listing column, so
//! its entries look the way they will once it opens.
//! [`FileSelect::set_flat`] replaces directory browsing with a recursive
//! file list beside the view. Paths are relative to the current directory.
//!
//! A host can provide the pane of a view, such as the diff view, with
//! [`FileSelect::provide_view`]. The pane shows wherever that view is the
//! view that shows. The browser can search a provided stock diff view. A
//! provided view can span the listing, as [`FileSelect::span_view`] says:
//! its pane shows every entry, and the selection follows its scroll. A
//! host adds other panes, such as terminals, as tabs after the view with
//! [`FileSelect::add_tab`]. These panes own their interactions, and they
//! stay as the browser moves.
//!
//! The browser watches the selected file and checks visible directories for
//! changes. [`FileSelect::refresh`] forces a read. The browser changes nothing
//! in the filesystem.

mod animated_pane;
mod binary;
mod column_metadata;
mod copied_image;
mod directory_watch;
mod embeds;
mod entry;
mod feed;
mod find;
mod find_worker;
mod flat;
mod flat_worker;
mod format;
mod gitignore;
mod host;
mod links;
mod listing;
mod mount;
mod navigate;
mod notes;
mod options;
mod paged_pane;
mod path;
mod presentation;
mod preview;
mod search;
mod side;
mod span;
mod status;
mod strip_pane;
mod style;
mod switcher;
mod tables;
#[cfg(test)]
mod test_support;
mod trail;
mod trajectory;
mod versioned;
mod video_player_pane;
mod view;
mod view_loader;
mod view_pane;
mod view_watch;
mod views;
mod wheel;

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use canopy::{
    Context, EventOutcome, NodeId, Register, ScriptEnum, Setup, TypedId, ViewContext, Widget,
    derive_commands,
    error::{Error, Result},
    geom::{Line, Point, Rect},
    input::{Event, Intent, key::Key},
    layout::{Direction, Layout, ScrollDirection, ScrollOp},
    render::Render,
    runtime::{NodeWakeHandle, NoticePost, PollLifetime},
    status::StatusItem,
    text::{self, SpanLine},
};
use canopy_markdown::host::ReaderEvents;
use canopy_widgets::{CLEAR_INTENT, ImageView, Menu, TableReader, editor::LineNumbers};

pub use crate::{
    animated_pane::AnimatedImagePane,
    column_metadata::{ChangeKind, ChangeLabel, Column, line_counts},
    entry::{Order, SortDirection},
    feed::{Feed, FeedWake, FeedWatch, WatchFeed, WatchFilter},
    find::FindProgress,
    find_worker::FindMode,
    gitignore::ignored_watch_filter,
    host::{PaneFooter, PaneKeys, PaneOptions, ViewContent},
    navigate::Position,
    notes::{NotesRoot, NotesRoots},
    options::{ColumnSettings, FileSelectOptions, ListingSettings, VideoFrames, ViewSettings},
    paged_pane::PagedImagePane,
    path::display_path,
    presentation::{
        ColumnPresentation, ColumnSlot, ListingPresentation, Presentation, TwoColumn,
        ViewPresentation,
    },
    preview::{
        AnimatedFrame, AnimatedImage, MediaFrame, MediaOpenSpec, MediaPlayback, MediaPlayer,
        MediaStatus, PagedFrame, PlaybackAudio, PreviewCancel, PreviewHandler, PreviewKind,
        PreviewMeta, PreviewOutput, PreviewParams, PreviewRegistry, ResolvedPreview, StripFrame,
        StripFrames,
    },
    span::{Anchor, Anchors},
    strip_pane::FilmstripPane,
    trail::{Trail, lexical as lexical_path},
    trajectory::HistoryPlace,
    video_player_pane::VideoPlayerPane,
    view::{PaneLayout, WidthPolicy},
    view_pane::IMAGE_VIEW_LIMIT,
    views::View,
};
use crate::{
    entry::Listing, find::FindState, find_worker::FindWorker, listing::ListingColumn, mount::Nodes,
    search::ViewSearch, view::ListingView, view_pane::ViewPane,
};

const VIEW_BINDINGS: &str = include_str!("view_bindings.luau");

/// Placeholder shown in place of a go-to-entry query that matches nothing.
const NO_MATCHES_PLACEHOLDER: &str = "<no matches>";

/// Three-pane filesystem browser widget.
#[allow(
    clippy::struct_excessive_bools,
    reason = "browser holds independent option and layout flags"
)]
pub struct FileSelect {
    /// The sole selection in a host-owned file preview. No directory is open.
    fixed_file: Option<entry::Entry>,
    /// Last painted focus state, including clicks a child handled itself.
    embedded_focus: bool,
    /// Most recent local Markdown destination waiting for the host.
    preview_link: Option<String>,
    /// A contact sheet needs the pane size from its first visible layout.
    awaiting_viewport: bool,
    pub(crate) initial_dir: PathBuf,
    /// The links crossed to reach `initial_dir`, which a reset restores.
    pub(crate) initial_trail: trail::Trail,
    pub(crate) current_dir: PathBuf,
    /// The links crossed to reach `current_dir`, which the parent key
    /// returns through and the header spells.
    pub(crate) trail: trail::Trail,
    /// Every entry read from the current directory, with the generation
    /// that changes whenever it does.
    pub(crate) directory: versioned::Versioned<Listing>,
    pub(crate) selected: Option<usize>,
    /// The parent listing, with its generation.
    pub(crate) parent: versioned::Versioned<Listing>,
    pub(crate) parent_selected: Option<usize>,
    pub(crate) sizing: WidthPolicy,
    pub(crate) view_syntax: String,
    /// Line numbers the text view shows.
    pub(crate) line_numbers: LineNumbers,
    /// The view order that the options give.
    pub(crate) view_order: canopy_options::Order<View>,
    /// What the selected entry is, which decides the built-in views that
    /// apply to it.
    pub(crate) view_subject: views::Subject,
    /// The views that the host provides, by view.
    pub(crate) provided: HashMap<View, host::ProvidedView>,
    /// A host pane that stands in for the view of one file, on the view's
    /// tab, such as an editor of the file.
    pub(crate) cover: Option<host::Cover>,
    /// The view switcher, once mounted.
    pub(crate) switcher: Option<TypedId<Menu>>,
    /// The switcher's modal session.
    pub(crate) switcher_session: canopy::input::ModalSession,
    /// The view that shows, or none when no view applies.
    pub(crate) view_shown: Option<View>,
    /// The view that the user picked ahead of the order, for a while.
    pub(crate) view_pick: Option<View>,
    /// Soft wrapping used by plain text and Markdown Source.
    pub(crate) source_wrap: canopy_widgets::editor::WrapMode,
    /// Loading notices stay outside text and copy payloads.
    pub(crate) view_notice: Option<String>,
    /// A view position waiting for its file to show: a followed link's
    /// anchor, or a restored location's position.
    pub(crate) pending_view: Option<trajectory::PendingView>,
    /// Where the browser has been, for back and forward.
    pub(crate) trajectory: trajectory::Trajectory,
    /// The places jumps left and reached.
    pub(crate) jumplist: trajectory::Jumplist,
    /// Where the browser stood as the open find started, for the jump that may
    /// follow. It is `None` while no find is open.
    pub(crate) jump_origin: Option<trajectory::Location>,
    /// The worker that loads what a Markdown note embeds and checks its
    /// links, once one asks.
    pub(crate) embed_loader: Option<embeds::EmbedLoader>,
    /// The shown Markdown reader's document: its epoch and the file it holds,
    /// which its links resolve from. It is `None` while another pane shows.
    pub(crate) markdown_document: Option<(u64, PathBuf)>,
    /// What the Markdown reader sends: followed links, requests for
    /// resources, and jumps. It is `None` until the reader mounts.
    pub(crate) reader_events: Option<ReaderEvents>,
    /// The host's notes root lookup.
    pub(crate) notes_roots: Option<NotesRoots>,
    /// The directory that the parent key does not go above, if the host set
    /// one.
    pub(crate) floor: Option<PathBuf>,
    /// How the reader's document's links resolve.
    pub(crate) links: embeds::Links,
    /// The readers that hosts mount and the browser serves.
    pub(crate) hosted_readers: Vec<embeds::HostedReader>,
    /// The Markdown preparation service that the browser's readers share:
    /// the host's, a deterministic driver, or a default that starts its
    /// workers when a reader first registers.
    pub(crate) markdown_executor: canopy_markdown::executor::MarkdownExecutor,
    /// Whether the views sit as centered columns.
    pub(crate) centered: bool,
    pub(crate) view_watch: Option<view_watch::FileWatch>,
    /// Images and pluggable document previews loaded off the key handler.
    pub(crate) images: view_loader::Images,
    /// Registry mapping file paths to pluggable [`PreviewHandler`]s.
    pub(crate) previews: preview::PreviewRegistry,
    /// Badge label of the active async preview, for the footer.
    pub(crate) view_preview_label: Option<&'static str>,
    /// Number of equidistant frames requested for strip previews (`0` = auto
    /// balanced grid).
    pub(crate) video_frames: usize,
    /// Whether animated GIF and WebP previews autoplay by default.
    pub(crate) animate_images: bool,
    pub(crate) directory_watch: directory_watch::DirectoryWatch,
    pub(crate) view_listing: versioned::Versioned<Option<Listing>>,
    pub(crate) view_counts: Option<entry::TextCounts>,
    /// Styled runs the host shows before the status in the footer.
    pub(crate) footer: Vec<StatusItem>,
    /// Optional host label shown before the header path.
    pub(crate) header_badge: String,
    /// Host spans at the left of the line below the header.
    pub(crate) subheader_leading: SpanLine<'static>,
    /// Host spans at the right of the line below the header.
    pub(crate) subheader_trailing: SpanLine<'static>,
    /// Changes whenever the listed directory changes.
    pub(crate) location_generation: u64,
    /// Counts the moves of the user's own that select an entry.
    pub(crate) selection_moves: u64,
    /// The wheel motion that steps the selection.
    pub(crate) wheel: wheel::WheelMotion,
    /// Wake handle the host reads when the browser changes.
    pub(crate) host_wake: Option<NodeWakeHandle>,
    /// The host's watch service; without one, the browser checks what it
    /// shows on a timer.
    pub(crate) watch_feed: Option<Box<dyn WatchFeed>>,
    /// The panes, once mounted.
    pub(crate) nodes: Option<Nodes>,
    /// The pane currently showing the view.
    pub(crate) view_pane: ViewPane,
    /// Which columns show beside the view, or none for the view alone.
    /// Canopy focus alone records which pane has the navigation keys.
    pub(crate) pane_layout: PaneLayout,
    /// The previous column layout before the most recent layout switch, so
    /// pressing a layout shortcut key a second time toggles back.
    pub(crate) previous_pane_layout: Option<PaneLayout>,
    /// Whether the persistent tabs show in a column of their own, right of
    /// the view, while any is open.
    pub(crate) split: bool,
    /// The column that had the keys before the listing took them, which the
    /// focus toggle gives them back to.
    pub(crate) keys_side: host::Side,
    /// Whether the tabs region of split mode shows.
    pub(crate) tabs_region_shown: bool,
    /// The attached panes that hold unsaved changes, as their host says.
    pub(crate) edited: Vec<NodeId>,
    /// The pane a layout change gives the keys to once the focus is back in
    /// the browser, as after the options panel chose the layout.
    pub(crate) pending_keys: Option<trajectory::Keys>,
    /// View search bar state, held query, and match counts.
    pub(crate) search: ViewSearch,
    /// The tabs a host added, and the tab that shows.
    pub(crate) tabs: host::Tabs,
    /// The generation of the ignore rules, which the watch filters and the
    /// flat listing's worker share.
    pub(crate) ignore_rules: gitignore::Rules,
    /// Failures a test injects into the tree effects of the tabs and the
    /// cover.
    #[cfg(test)]
    pub(crate) faults: host::Faults,
    /// The pane a host placed left of the flat listing.
    pub(crate) side_pane: Option<NodeId>,
    /// The recursive search, while its pane replaces the current listing.
    pub(crate) find: Option<FindState>,
    /// One reusable worker, created on the first nonempty find.
    pub(crate) finder: Option<FindWorker>,
    /// The recursive browsing corpus, independent of any find query.
    pub(crate) flat: Option<flat::Flat>,
    /// The listing view: columns, order, and dotfiles.
    pub(crate) view: ListingView,
    /// The browser's options, and the values it applied last.
    pub(crate) options: canopy_options::Follower<FileSelectOptions>,
    /// Host-supplied mode presentation and default overrides.
    pub(crate) presentation: Presentation,
}

impl FileSelect {
    /// Show a single read-only file in the host's pane. The host keeps the
    /// file immutable and available until it removes the widget. Use the
    /// original basename for format detection.
    ///
    /// The viewer starts without taking focus. Call [`Self::focus_view`]
    /// to enter it. There is no directory listing, watch, or filesystem
    /// resolution of Markdown resources. The host receives local links
    /// through [`Self::take_preview_link`].
    pub fn preview_file(path: &Path, previews: PreviewRegistry) -> Result<Self> {
        let metadata = fs::symlink_metadata(path).map_err(Error::app)?;
        if !metadata.is_file() {
            return Err(Error::Invalid("a preview requires a regular file".into()));
        }
        let mut viewer = Self::empty(PathBuf::new(), directory_watch::DirectoryWatch::new(None));
        viewer.fixed_file = Some(entry::Entry::placeholder_file(path.to_path_buf()));
        viewer.pane_layout = PaneLayout::One;
        Ok(viewer.with_previews(previews))
    }

    /// Set the contact sheet frame count before mounting the viewer.
    #[must_use]
    pub fn with_video_frames(mut self, frames: VideoFrames) -> Self {
        self.video_frames = frames.count();
        self
    }

    /// Apply the host's frame count to the contact sheet. A change keeps
    /// a live player at its current position.
    pub fn set_video_frames(
        &mut self,
        context: &mut dyn Context,
        frames: VideoFrames,
    ) -> Result<()> {
        if self.video_frames != frames.count() {
            self.video_frames = frames.count();
            if self.view_pane == ViewPane::Strip {
                self.show_selected_view(context)?;
            }
        }
        Ok(())
    }

    /// Take the latest local link from [`Self::preview_file`]. The reader
    /// decodes the path and optional #fragment, except for wikilinks.
    /// The host resolves this destination in its own namespace. A follow
    /// wakes the host registered with [`Self::set_host_wake`].
    pub fn take_preview_link(&mut self) -> Option<String> {
        self.preview_link.take()
    }

    /// Register pluggable document preview handlers before the browser mounts.
    #[must_use]
    pub fn with_previews(mut self, previews: preview::PreviewRegistry) -> Self {
        self.previews = previews;
        self
    }

    /// Replace the active preview registry (for example after a program option
    /// such as `programs.ffmpeg` changes) and refresh the current view.
    pub fn set_previews(
        &mut self,
        context: &mut dyn Context,
        previews: preview::PreviewRegistry,
    ) -> Result<()> {
        self.previews = previews;
        self.images.reset();
        self.show_selected_view(context)
    }

    /// Return the active preview registry.
    #[must_use]
    pub fn previews(&self) -> &preview::PreviewRegistry {
        &self.previews
    }

    /// Reject filesystem commands before they can inspect a path.
    fn require_browser(&self) -> Result<()> {
        if self.fixed_file.is_some() {
            return Err(Error::Invalid(
                "a file preview cannot browse directories".into(),
            ));
        }
        Ok(())
    }

    /// Return the panes, or an error before the browser mounts.
    pub(crate) fn nodes(&self) -> Result<Nodes> {
        self.nodes
            .ok_or_else(|| Error::NotFound("browser panes".into()))
    }

    /// Return the query in `mode`, or empty text outside it.
    fn find_query(&self, mode: FindMode) -> String {
        self.find
            .as_ref()
            .filter(|find| find.mode == mode)
            .map_or_else(String::new, |find| find.query().to_owned())
    }
}

#[derive_commands]
impl FileSelect {
    /// Open a filesystem browser at `path`, as walked: the browser lists its
    /// physical directory, and crosses each symlink on the way, as `l`
    /// would. The parent key then returns through those links, and the
    /// header spells the path as given. `.` and `..` resolve by text, as
    /// `cd` does.
    pub fn new_walked(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let (directory, trail) =
            trail::Trail::walk(path).map_err(|error| path::io_error(path, &error))?;
        let mut selector = Self::new(&directory)?;
        selector.initial_trail = trail.clone();
        selector.trail = trail;
        // The trail can lead back to a link's directory rather than the
        // physical parent, which is what the listing above holds.
        selector.reload_parent();
        let parent = selector.parent_place().map(|place| place.directory);
        selector.directory_watch.track_parent(parent.as_deref());
        Ok(selector)
    }

    /// Open a filesystem browser at `path`.
    pub fn new(path: impl AsRef<Path>) -> Result<Self> {
        let path = fs::canonicalize(path.as_ref())
            .map_err(|error| path::io_error(path.as_ref(), &error))?;
        if !path.is_dir() {
            return Err(Error::Invalid(format!(
                "not a directory: {}",
                path.display()
            )));
        }
        let watch = directory_watch::DirectoryWatch::new(Some(&path));
        let mut selector = Self::empty(path, watch);
        selector.reload(None)?;
        Ok(selector)
    }

    /// Build the shared viewer and browser state without inspecting a
    /// directory.
    fn empty(path: PathBuf, directory_watch: directory_watch::DirectoryWatch) -> Self {
        Self {
            fixed_file: None,
            embedded_focus: false,
            preview_link: None,
            awaiting_viewport: false,
            initial_dir: path.clone(),
            initial_trail: trail::Trail::default(),
            current_dir: path,
            trail: trail::Trail::default(),
            directory: versioned::Versioned::default(),
            selected: None,
            parent: versioned::Versioned::default(),
            parent_selected: None,
            sizing: WidthPolicy::default(),
            view_syntax: String::new(),
            line_numbers: LineNumbers::None,
            view_order: canopy_options::Order::default(),
            view_subject: views::Subject::Nothing,
            provided: HashMap::new(),
            cover: None,
            switcher: None,
            switcher_session: canopy::input::ModalSession::new(),
            view_shown: None,
            view_pick: None,
            source_wrap: canopy_widgets::editor::WrapMode::Soft,
            view_notice: None,
            pending_view: None,
            trajectory: trajectory::Trajectory::default(),
            jumplist: trajectory::Jumplist::default(),
            jump_origin: None,
            embed_loader: None,
            markdown_document: None,
            reader_events: None,
            notes_roots: None,
            floor: None,
            links: embeds::Links::default(),
            hosted_readers: Vec::new(),
            markdown_executor: canopy_markdown::executor::MarkdownExecutor::default(),
            centered: false,
            view_watch: None,
            images: view_loader::Images::default(),
            previews: preview::PreviewRegistry::default(),
            view_preview_label: None,
            video_frames: 0,
            animate_images: true,
            directory_watch,
            view_listing: versioned::Versioned::default(),
            view_counts: None,
            footer: Vec::new(),
            header_badge: String::new(),
            subheader_leading: SpanLine::new(),
            subheader_trailing: SpanLine::new(),
            location_generation: 0,
            selection_moves: 0,
            wheel: wheel::WheelMotion::default(),
            host_wake: None,
            watch_feed: None,
            nodes: None,
            view_pane: ViewPane::Text,
            pane_layout: PaneLayout::Three,
            previous_pane_layout: None,
            split: false,
            keys_side: host::Side::View,
            tabs_region_shown: false,
            edited: Vec::new(),
            pending_keys: None,
            search: ViewSearch::default(),
            tabs: host::Tabs::default(),
            ignore_rules: gitignore::Rules::default(),
            #[cfg(test)]
            faults: host::Faults::default(),
            side_pane: None,
            find: None,
            finder: None,
            flat: None,
            view: ListingView::default(),
            options: canopy_options::Follower::standalone(),
            presentation: Presentation::default(),
        }
    }

    /// Select an entry by its exact display name.
    /// @param name Entry name without a directory suffix.
    #[command]
    #[allow(
        clippy::needless_pass_by_value,
        reason = "command arguments are owned values"
    )]
    pub fn select_named(&mut self, context: &mut dyn Context, name: String) -> Result<()> {
        self.select_entry_named(context, &name)
    }

    /// Move the active listing's selection by a signed entry count.
    /// @param delta Negative values move up; positive values move down.
    #[command(group = "Listing")]
    pub fn select_by(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        self.move_selection(context, delta)
    }

    /// Move the active listing's selection for one event of a wheel over the
    /// view. A swipe sends many events and moves the selection once, then
    /// slowly while it goes on. A zoomed image pans instead, so nothing moves.
    /// @param delta Negative values move up; positive values move down.
    #[command(group = "Listing")]
    pub fn flick_by(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        if self.view_image_zoomed(context) || !self.wheel.event(context.now()) {
            return Ok(());
        }
        let moved = self.move_selection(context, delta);
        self.wheel.stepped(context.now());
        moved
    }

    /// Select the first entry of the active listing.
    #[command(group = "Listing")]
    pub fn select_first(&mut self, context: &mut dyn Context) -> Result<()> {
        self.move_selection(context, i32::MIN)
    }

    /// Select the last entry of the active listing.
    #[command(group = "Listing")]
    pub fn select_last(&mut self, context: &mut dyn Context) -> Result<()> {
        self.move_selection(context, i32::MAX)
    }

    /// Move the parent column's selection by a signed count of
    /// directories, and list the directory it reaches, as entering it from
    /// the parent would. Entries that are not directories are passed over,
    /// and at either end of the column nothing moves. A flat listing or a
    /// find has no parent column to move in, and the floor of a vault keeps
    /// the browser within it.
    /// @param delta Negative values move up; positive values move down.
    #[command]
    pub fn select_parent_by(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        self.step_sibling(context, delta)
    }

    /// Move the active listing's selection by whole pages.
    /// @param delta Negative values move up; positive values move down.
    #[command(group = "Listing")]
    pub fn page_select(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        self.move_selection_pages(context, delta)
    }

    /// Enter the selected directory, or focus an ordinary file's view.
    /// A find result does the same from the directory that holds it: a
    /// directory opens, and a file is selected in its directory with its
    /// view focused. A directory that is gone gives way to the nearest
    /// ancestor that exists, and a warning names it.
    #[command(group = "Listing")]
    pub fn open_selected(&mut self, context: &mut dyn Context) -> Result<()> {
        self.activate_selected(context)
    }

    /// Reveal the selected search result or flat file: list the directory
    /// that holds it, with the entry selected there. Any search closes.
    #[command(
        label = "Show in its directory",
        group = "Go to",
        enabled = "reveal_status"
    )]
    pub fn go_here(&mut self, context: &mut dyn Context) -> Result<()> {
        self.reveal_selected(context)
    }

    /// Admit [`Self::go_here`] while the listing holds entries of other
    /// directories: the results of a find, or the files of flat style.
    #[expect(clippy::unnecessary_wraps, reason = "an enabled hook returns a result")]
    fn reveal_status(&self, _: &dyn ViewContext) -> Result<canopy::commands::CommandStatus> {
        Ok(if self.find.is_some() || self.flat() {
            canopy::commands::CommandStatus::Enabled
        } else {
            canopy::commands::CommandStatus::Disabled("the listing is the directory".into())
        })
    }

    /// Return to the parent directory and select the directory just left.
    /// In flat style, keep the selected file under the new root. A parent
    /// that is gone gives way to the nearest ancestor that exists, at or
    /// below the floor, and a warning names the directory that is gone.
    #[command(group = "Listing")]
    pub fn open_parent(&mut self, context: &mut dyn Context) -> Result<()> {
        self.navigate_parent(context)
    }

    /// Go to the physical location of the place that shows: the directory
    /// that the crossed links lead to, with the same entry selected, and no
    /// links crossed. The header then shows the physical path, and the
    /// parent key goes to the physical parent. Back returns to the path as
    /// walked. Outside a link, a warning says so.
    #[command(group = "Go to")]
    pub fn go_to_target(&mut self, context: &mut dyn Context) -> Result<()> {
        self.go_to_physical(context)
    }

    /// Open `path`, selecting it when it is not a directory.
    ///
    /// A directory becomes the current listing. Anything else opens the
    /// directory that holds it and selects that entry, so the view shows
    /// it. A path the filesystem cannot reach leaves the browser where it is.
    /// @param path The directory to list, or the entry to select.
    #[command]
    pub fn warp_to(&mut self, context: &mut dyn Context, path: String) -> Result<()> {
        self.warp_to_path(context, PathBuf::from(path))
    }

    /// List `directory` and select `selected` in it.
    ///
    /// This restores a [`Position`]. The selection is best effort: a directory
    /// that no longer holds `selected` is listed from its first entry, because
    /// the directory is the place and the entry only the spot within it. A
    /// directory the filesystem cannot list leaves the browser where it is.
    /// @param directory The directory to list.
    /// @param selected The name of the entry to select, or "" for the first.
    #[command]
    #[allow(
        clippy::needless_pass_by_value,
        reason = "command arguments are owned values"
    )]
    pub fn open_directory(
        &mut self,
        context: &mut dyn Context,
        directory: String,
        selected: String,
    ) -> Result<()> {
        let selected = (!selected.is_empty()).then_some(selected);
        self.go_to(context, Path::new(&directory), selected.as_deref())
    }

    /// Scroll the view pane that shows: the text view, the directory
    /// view, a table, the Markdown reader, or an attached pane. An image
    /// ignores it.
    /// @param delta Negative values move up; positive values move down.
    #[command(group = "View")]
    pub fn scroll_view(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        self.scroll_view_content(context, ScrollOp::By(0, delta))
    }

    /// Scroll the view pane that shows by whole pages, and a table's
    /// selected cell with them, or in split mode the tab while the tabs
    /// column has the keys. An image ignores it.
    /// @param delta Negative values move up; positive values move down.
    #[command(group = "View")]
    pub fn page_view(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        self.scroll_keyed(context, ScrollOp::pages(delta))
    }

    /// Scroll the view pane that shows to its first row, which a table
    /// that selects a cell selects, or in split mode the tab while the tabs
    /// column has the keys. An image ignores it.
    #[command(group = "View")]
    pub fn view_top(&mut self, context: &mut dyn Context) -> Result<()> {
        self.scroll_keyed(context, ScrollOp::To(Point { x: 0, y: 0 }))
    }

    /// Scroll the view pane that shows to its last row, which a table that
    /// selects a cell selects, or in split mode the tab while the tabs
    /// column has the keys. An image ignores it.
    #[command(group = "View")]
    pub fn view_bottom(&mut self, context: &mut dyn Context) -> Result<()> {
        self.scroll_keyed(context, ScrollOp::To(Point { x: 0, y: u32::MAX }))
    }

    /// Show the view alone, in the one-column layout, and give it the
    /// navigation keys.
    ///
    /// Focus goes to the view region, or into an attached pane that takes
    /// the keys itself, such as a terminal.
    #[command(label = "Show the view alone", group = "View")]
    pub fn enter_view(&mut self, context: &mut dyn Context) -> Result<()> {
        self.apply_pane_count(context, 1)?;
        self.record_view_focus(context);
        Ok(())
    }

    /// Give the view the navigation keys.
    ///
    /// Focus goes to the view region, or into an attached pane that takes
    /// the keys itself. The view takes the current listing's background,
    /// and the listing keeps its selection.
    #[command(group = "View")]
    pub fn focus_view(&mut self, context: &mut dyn Context) -> Result<()> {
        self.give_view_keys(context)?;
        self.record_view_focus(context);
        Ok(())
    }

    /// Go back to the place the browser was before its last move: a
    /// directory the listing went to, a file the view read, or a jump. The
    /// place comes back as the browser left it: its entry, the side that had
    /// the keys, and where the view showed the file.
    #[command(group = "Go to")]
    pub fn back(&mut self, context: &mut dyn Context) -> Result<()> {
        self.step_trajectory(context, -1)
    }

    /// Go forward again along the locations that back left.
    #[command(group = "Go to")]
    pub fn forward(&mut self, context: &mut dyn Context) -> Result<()> {
        self.step_trajectory(context, 1)
    }

    /// Go to the place of the history at `index`, which [`Self::history`]
    /// returned, as steps of back or forward would. The places between stay,
    /// so back and forward walk on from there, and an older place keeps
    /// where the browser stood ahead of it.
    /// @param index The place's index, from the history.
    #[command]
    pub fn go_to_history(&mut self, context: &mut dyn Context, index: usize) -> Result<()> {
        self.step_to_history(context, index)
    }

    /// Jump to the place of the jumplist at `index`, which [`Self::jumps`]
    /// returned. The jump is a move of the history, so back returns from it.
    /// @param index The place's index, from the jumplist.
    #[command]
    pub fn go_to_jump(&mut self, context: &mut dyn Context, index: usize) -> Result<()> {
        self.jump_to_place(context, index)
    }

    /// Give the navigation keys back to the listing. In the one-column
    /// layout, the listing stays hidden, and the view keeps the keys.
    #[command(group = "View")]
    pub fn exit_view(&mut self, context: &mut dyn Context) -> Result<()> {
        self.give_listing_keys(context)
    }

    /// Give the navigation keys to the pane the host placed left of the
    /// flat listing, when it shows.
    #[command]
    pub fn focus_side(&mut self, context: &mut dyn Context) -> Result<()> {
        self.give_side_keys(context)
    }

    /// Return whether the host's side pane shows, for key actions that
    /// move between the columns.
    #[command]
    #[must_use]
    pub fn side_shown(&self) -> bool {
        self.side_shown_now()
    }

    /// Return whether the current listing (or an open find in its place) shows,
    /// for key actions that move between the columns.
    #[command]
    #[must_use]
    pub fn listing_shown(&self) -> bool {
        self.visible_columns().contains(&ColumnSlot::Listing)
    }

    /// Return whether the host's side pane has the navigation keys.
    #[command]
    #[must_use]
    pub fn side_focused(&self, context: &dyn Context) -> bool {
        self.side_has_keys(context)
    }

    /// Show the tab at `index`, clamped to the last.
    ///
    /// Tab 0 is the view's, and each tab a host added follows it. While the
    /// view has the keys, the tab that shows takes them.
    /// @param index The tab to show.
    #[command]
    pub fn select_tab(&mut self, context: &mut dyn Context, index: usize) -> Result<()> {
        self.activate_tab(context, index)
    }

    /// Show the persistent tab at `index` in the tabs region of split mode,
    /// as a click on its bar does.
    /// @param index The tab to show, from 0 for the first persistent tab.
    #[command(hidden)]
    pub fn select_column_tab(&mut self, context: &mut dyn Context, index: usize) -> Result<()> {
        self.activate_tab(context, index + 1)
    }

    /// Show the persistent tabs, such as terminals and editors, in a column
    /// of their own, right of the view, or in the view region again. The
    /// columns.split option keeps the choice.
    #[command(group = "Tabs")]
    pub fn toggle_split(&mut self, context: &mut dyn Context) -> Result<()> {
        self.write_options(context, |options| {
            options.columns.split = !options.columns.split;
        })
    }

    /// Return whether the persistent tabs show in a column of their own,
    /// for key actions that move between the columns.
    /// @return True in split mode while a tab is open.
    #[command]
    #[must_use]
    pub fn split_shown(&self) -> bool {
        self.split_shown_now()
    }

    /// Give the keys to the tabs column of split mode, or to the view while
    /// the column does not show.
    #[command(group = "Tabs")]
    pub fn focus_tabs(&mut self, context: &mut dyn Context) -> Result<()> {
        self.give_tabs_keys(context)
    }

    /// Return whether the tabs column of split mode has the keys.
    #[command]
    #[must_use]
    pub fn tabs_focused(&self, context: &dyn Context) -> bool {
        self.tabs_have_keys(context)
    }

    /// Show the tab `delta` places from the active one, wrapping around: in
    /// split mode among the persistent tabs alone. Without a tab beside the
    /// view's, a warning says so.
    /// @param delta Negative values move left; positive values move right.
    #[command(group = "Tabs")]
    pub fn cycle_tab(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        self.step_tab(context, delta)
    }

    /// Return the index of the active tab, for automation.
    /// @return 0 for the view's tab, then 1 for each tab a host added.
    #[command]
    #[must_use]
    pub fn active_tab(&self) -> usize {
        self.tabs.active
    }

    /// Return the labels of the tabs, for automation.
    /// @return The view's label first, or no labels while no persistent tab
    /// is open.
    #[command]
    #[must_use]
    pub fn tab_labels(&self) -> Vec<String> {
        self.current_tab_labels()
    }

    /// Return focus to the listing. What the user began in the view takes
    /// the step first: a zoomed image pans left, and a table's selected
    /// cell and a Markdown text selection move left. A view that
    /// [`Self::pan_view`] scrolled sideways keeps its place.
    #[command(group = "View")]
    pub fn back_from_view(&mut self, context: &mut dyn Context) -> Result<()> {
        if self.view_claims_left(context)? {
            return self.pan_view_by(context, ScrollDirection::Left);
        }
        self.give_listing_keys(context)
    }

    /// In split mode, give the tabs column the keys. What the user began in
    /// the view takes the step first: a zoomed image pans right to its edge,
    /// and a table's selected cell and a Markdown text selection move right.
    /// The step never scrolls the view sideways: [`Self::pan_view`] does.
    #[command(group = "View")]
    pub fn forward_from_view(&mut self, context: &mut dyn Context) -> Result<()> {
        if self.view_steps_right(context)? {
            return self.pan_view_by(context, ScrollDirection::Right);
        }
        if self.split_shown_now() {
            return self.give_tabs_keys(context);
        }
        Ok(())
    }

    /// Return whether the image, paged page, or inspected strip frame is
    /// larger than its viewport.
    #[command]
    #[must_use]
    pub fn view_image_zoomed(&self, context: &dyn Context) -> bool {
        let Some(nodes) = self.nodes else {
            return false;
        };
        match self.view_pane {
            ViewPane::Image => context.view_of(nodes.image).is_some_and(|view| {
                let size = view.content_size();
                view.canvas.w > size.w || view.canvas.h > size.h
            }),
            ViewPane::Animated => context
                .with_widget(nodes.animated, |pane: &AnimatedImagePane| {
                    Ok(pane.is_zoomed(context))
                })
                .unwrap_or(false),
            ViewPane::Paged => context
                .with_widget(nodes.paged, |pane: &PagedImagePane| {
                    Ok(pane.is_zoomed(context))
                })
                .unwrap_or(false),
            ViewPane::Strip => context
                .with_widget(nodes.strip, |pane: &FilmstripPane| {
                    Ok(pane.is_inspect_zoomed(context))
                })
                .unwrap_or(false),
            _ => false,
        }
    }

    /// Step the current paged document view (or pinned paged tab, or inspected
    /// video frame) by `delta` pages/frames.
    /// @param delta Negative moves backward; positive moves forward.
    #[command(group = "View")]
    pub fn step_page(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        self.step_paged_view(context, delta)
    }

    /// Jump to 1-based `page` in a paged visual document view (clamped to the
    /// document's page range).
    /// @param page 1-based page number.
    #[command(group = "View")]
    pub fn go_to_page(&mut self, context: &mut dyn Context, page: usize) -> Result<()> {
        let zero_based = page.saturating_sub(1);
        self.request_paged_page(context, zero_based)
    }

    /// Return the 1-based page currently shown by a paged visual view (such as
    /// a PDF), or nil when another view shows.
    #[command]
    pub fn view_page(&self, context: &dyn Context) -> Result<Option<usize>> {
        if self.view_pane != ViewPane::Paged {
            return Ok(None);
        }
        context.with_widget(self.nodes()?.paged, |pane: &PagedImagePane| {
            Ok((pane.page_count() > 0).then_some(pane.page() + 1))
        })
    }

    /// Return the total number of pages in the currently shown paged visual
    /// document, or nil when another view shows.
    #[command]
    pub fn view_page_count(&self, context: &dyn Context) -> Result<Option<usize>> {
        if self.view_pane != ViewPane::Paged {
            return Ok(None);
        }
        context.with_widget(self.nodes()?.paged, |pane: &PagedImagePane| {
            Ok((pane.page_count() > 0).then_some(pane.page_count()))
        })
    }

    /// Launch video playback when focused on a video contact sheet (or pinned
    /// video tab).
    #[command(group = "View")]
    pub fn start_playback(&mut self, context: &mut dyn Context) -> Result<()> {
        self.start_playback_with_audio(context, PlaybackAudio::default())
    }

    /// Toggle playback on an animated image or video, or launch playback on a
    /// video contact sheet.
    #[command(group = "View")]
    pub fn toggle_playback(&mut self, context: &mut dyn Context) -> Result<()> {
        let _ = self.toggle_media_playback(context)?;
        Ok(())
    }

    /// Toggle or start media playback on animated images and video strips, or
    /// page the view down by one page on other content.
    #[command(group = "View")]
    pub fn play_or_page(&mut self, context: &mut dyn Context) -> Result<()> {
        if self.toggle_media_playback(context)? {
            return Ok(());
        }
        self.page_view(context, 1)
    }

    /// Step backward or forward by `delta` frames on an animated image.
    #[command(group = "View")]
    pub fn step_media_frame(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        let _ = self.step_media_frame_by(context, delta)?;
        Ok(())
    }

    /// Seek active video playback relatively by `delta_secs`.
    #[command(group = "View")]
    pub fn seek_media(&mut self, context: &mut dyn Context, delta_secs: f64) -> Result<()> {
        let _ = self.seek_active_media(context, delta_secs)?;
        Ok(())
    }

    /// Toggle audio mute on active video playback.
    #[command(group = "View")]
    pub fn toggle_mute(&mut self, context: &mut dyn Context) -> Result<()> {
        let _ = self.toggle_active_mute(context)?;
        Ok(())
    }

    /// Set absolute audio volume (`0.0..=1.0`) on active video playback.
    #[command(group = "View")]
    pub fn set_volume(&mut self, context: &mut dyn Context, volume: f32) -> Result<()> {
        let _ = self.set_active_volume(context, volume)?;
        Ok(())
    }

    /// Return whether an animated image or video in the view is currently
    /// playing, for automation.
    #[command]
    #[must_use]
    pub fn view_playing(&self, context: &dyn Context) -> bool {
        self.media_playing(context)
    }

    /// Return the active video playback position in seconds, or nil when not
    /// playing video.
    #[command]
    #[must_use]
    pub fn view_playback_position(&self, context: &dyn Context) -> Option<f64> {
        self.media_playback_position(context)
    }

    /// Return the total frame count of the active animated image or video
    /// contact sheet, or nil when another view shows.
    #[command]
    #[must_use]
    pub fn view_frame_count(&self, context: &dyn Context) -> Option<usize> {
        self.media_frame_count(context)
    }

    /// Return the zero-based current frame index of the active animated image
    /// or inspected contact-sheet frame, or nil when unavailable.
    #[command]
    #[must_use]
    pub fn view_frame_index(&self, context: &dyn Context) -> Option<usize> {
        self.media_frame_index(context)
    }

    /// Give the listing the navigation keys from the view or the tabs
    /// column, or give them back from the listing to the column that had
    /// them last.
    #[command(group = "View")]
    pub fn toggle_view_focus(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Some(side) = self.side_with_keys(context) {
            self.keys_side = side;
            return self.give_listing_keys(context);
        }
        match self.keys_side {
            host::Side::Tabs if self.split_shown_now() => self.give_tabs_keys(context),
            _ => self.give_view_keys(context),
        }
    }

    /// Open the go-to-entry field above the current column. Typed text
    /// fuzzy-matches its rows, including active Find results. Enter selects
    /// the chosen match there without clearing the existing filter, then
    /// opens it as `open_selected` does, or gives a flat listing's view the
    /// keys.
    #[command(group = "Find")]
    pub fn start_jump(&mut self, context: &mut dyn Context) -> Result<()> {
        self.focus_find_mode(context, FindMode::Jump)
    }

    /// Rank the current column, including any active Find results, in the
    /// go-to-entry field. Matching is fuzzy and ignores case; the best match
    /// is selected first.
    /// @param pattern The fuzzy query. Empty text shows every entry.
    #[command]
    #[allow(
        clippy::needless_pass_by_value,
        reason = "command arguments are owned values"
    )]
    pub fn set_jump(&mut self, context: &mut dyn Context, pattern: String) -> Result<()> {
        self.replace_find_pattern(context, &pattern, FindMode::Jump)
    }

    /// Return the go-to-entry query, or empty text outside jump.
    #[command]
    #[must_use]
    pub fn jump_query(&self) -> String {
        self.find_query(FindMode::Jump)
    }

    /// Stop a table's cell selection, end what the focused reader has
    /// open, refit a focused zoomed image, leave find or jump, or clear the
    /// view search. One call ends one of these.
    #[command(group = "View")]
    pub fn cancel(&mut self, context: &mut dyn Context) -> Result<()> {
        self.cancel_view(context).map(|_| ())
    }

    /// Replace the current listing with recursive glob find, or focus its
    /// field.
    #[command(group = "Find")]
    pub fn start_find(&mut self, context: &mut dyn Context) -> Result<()> {
        self.focus_find_mode(context, FindMode::Glob)
    }

    /// Replace the current listing with recursive content find, or focus its
    /// field.
    #[command(group = "Find")]
    pub fn start_grep(&mut self, context: &mut dyn Context) -> Result<()> {
        self.focus_find_mode(context, FindMode::Grep)
    }

    /// Replace the current listing with a fuzzy find over relative paths, or
    /// focus its field.
    #[command(group = "Find")]
    pub fn start_fuzzy(&mut self, context: &mut dyn Context) -> Result<()> {
        self.focus_find_mode(context, FindMode::Fuzzy)
    }

    /// Restart find below the current directory with a case-sensitive glob.
    /// A glob without a slash matches basenames at every depth. A slash makes
    /// it relative to the current directory; `**` spans directories.
    /// @param pattern The glob. Empty text cancels the search and clears
    /// results.
    #[command]
    #[allow(
        clippy::needless_pass_by_value,
        reason = "command arguments are owned values"
    )]
    pub fn set_find_glob(&mut self, context: &mut dyn Context, pattern: String) -> Result<()> {
        self.replace_find_pattern(context, &pattern, FindMode::Glob)
    }

    /// Restart find below the current directory with a smart-case regex.
    /// Literal uppercase letters make matching case-sensitive; otherwise
    /// matching ignores case. Escapes such as `\S` do not change case handling.
    /// Results are the files whose contents match, streamed as they are found.
    /// @param pattern The regex. Empty text cancels search and clears results.
    #[command]
    #[allow(
        clippy::needless_pass_by_value,
        reason = "command arguments are owned values"
    )]
    pub fn set_find_grep(&mut self, context: &mut dyn Context, pattern: String) -> Result<()> {
        self.replace_find_pattern(context, &pattern, FindMode::Grep)
    }

    /// Restart find below the current directory with a fuzzy path query.
    ///
    /// Matches rank best first, preferring matches that start a path
    /// component and runs of consecutive characters. Spaces separate terms
    /// that must all match, and fzf's `^`, `$`, `'`, and `!` anchor, quote, or
    /// negate a term. A term with an uppercase letter matches case.
    /// @param pattern The query. Empty text cancels the search and clears
    /// results.
    #[command]
    #[allow(
        clippy::needless_pass_by_value,
        reason = "command arguments are owned values"
    )]
    pub fn set_find_fuzzy(&mut self, context: &mut dyn Context, pattern: String) -> Result<()> {
        self.replace_find_pattern(context, &pattern, FindMode::Fuzzy)
    }

    /// Follow the find field's text.
    /// @param pattern The field's new text.
    #[command(hidden)]
    pub fn find_changed(&mut self, context: &mut dyn Context, pattern: String) -> Result<()> {
        self.restart_find(context, pattern)
    }

    /// Answer Enter in the find field. A jump closes and opens the chosen
    /// match: a directory is entered, and a file's view takes the keys. A
    /// jump without a match gives the listing the keys. Any other search
    /// stays open and gives its results the keys. An empty search has
    /// nothing to show, so it closes find instead. A query that does not
    /// compile fails with its fault and keeps the field, so the user can
    /// fix the query.
    #[command(hidden)]
    pub fn find_submit(&mut self, context: &mut dyn Context) -> Result<()> {
        match &self.find {
            Some(find) if find.mode == FindMode::Jump => self.commit_jump(context),
            Some(find) if find.query().is_empty() => self.close_find(context),
            Some(find) => match find.error() {
                Some(error) => Err(Error::app(error.to_owned())),
                None => self.find_results(context),
            },
            _ => self.find_results(context),
        }
    }

    /// Follow the view search field's text.
    /// @param text The field's new text.
    #[command(hidden)]
    pub fn search_changed(&mut self, context: &mut dyn Context, text: String) {
        self.record_search(context, text);
    }

    /// Close the search bar, keeping the query and its highlights.
    #[command(hidden)]
    pub fn search_submit(&mut self, context: &mut dyn Context) -> Result<()> {
        self.commit_search(context)
    }

    /// Give the results the keyboard, even while find is running or empty.
    #[command(group = "Find")]
    pub fn find_results(&mut self, context: &mut dyn Context) -> Result<()> {
        if self.find.is_some() {
            context.set_focus(self.nodes()?.root)?;
        }
        Ok(())
    }

    /// Cancel the current jump or find. A jump over filtered results restores
    /// that filter and its selection; otherwise restore the directory listing.
    #[command(group = "Find")]
    pub fn close_find(&mut self, context: &mut dyn Context) -> Result<()> {
        self.leave_find(context)
    }

    /// Return the current find glob, or empty text outside glob find.
    #[command]
    #[must_use]
    pub fn find_glob(&self) -> String {
        self.find_query(FindMode::Glob)
    }

    /// Return the current content-search regex, or empty text outside it.
    #[command]
    #[must_use]
    pub fn find_grep(&self) -> String {
        self.find_query(FindMode::Grep)
    }

    /// Return the current fuzzy query, or empty text outside fuzzy find.
    #[command]
    #[must_use]
    pub fn find_fuzzy(&self) -> String {
        self.find_query(FindMode::Fuzzy)
    }

    /// Return the find input mode for automation.
    /// @return The mode, or nil outside find.
    #[command]
    #[must_use]
    pub fn find_mode(&self) -> Option<FindMode> {
        self.find.as_ref().map(|find| find.mode)
    }

    /// Return the progress of the find for automation.
    /// @return The progress, which is `closed` outside find.
    #[command]
    #[must_use]
    pub fn find_state(&self) -> FindProgress {
        self.find
            .as_ref()
            .map_or(FindProgress::Closed, FindState::progress)
    }

    /// Return the number of find results received so far.
    #[command]
    #[must_use]
    pub fn find_count(&self) -> usize {
        self.find
            .as_ref()
            .map_or(0, |find| find.listing.entries.len())
    }

    /// Open the search bar at the top of the view pane and give it the
    /// keyboard. The query matches as a ripgrep regular expression in text,
    /// a diff, rendered Markdown, or a table. Image and directory views have
    /// nothing to search. A new search starts empty, dropping a held query
    /// and its highlights.
    #[command(group = "View")]
    pub fn start_search(&mut self, context: &mut dyn Context) -> Result<()> {
        self.open_search(context)
    }

    /// Highlight the matches of `text` and show the bar for a nonempty query.
    /// Every view reveals the first match on screen or below, the Markdown
    /// reader once its matches publish.
    ///
    /// @param text The ripgrep regular expression to find. Empty text removes
    /// the highlights, and an invalid expression highlights nothing.
    #[command]
    pub fn search_view(&mut self, context: &mut dyn Context, text: String) -> Result<()> {
        self.set_search(context, text)
    }

    /// Move to another view search match.
    /// @param delta Matches to move; negative values move backward.
    #[command(group = "View")]
    pub fn search_next(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        self.navigate_search(context, delta)
    }

    /// Close the search bar and remove the view highlights.
    #[command(group = "View")]
    pub fn clear_search(&mut self, context: &mut dyn Context) -> Result<()> {
        self.reset_search(context)
    }

    /// Return the number of view search matches, for automation.
    #[command]
    pub fn search_matches(&self, context: &dyn Context) -> Result<usize> {
        Ok(self.displayed_search_status(context)?.0)
    }

    /// Return the one-based position of the current view search match.
    /// @return The position, or 0 when there is no current match.
    #[command]
    pub fn search_position(&self, context: &dyn Context) -> Result<usize> {
        Ok(self.displayed_search_status(context)?.1)
    }

    /// Return the open view search, for automation.
    /// @return "search", or an empty string when the search bar is closed.
    #[command]
    #[must_use]
    pub fn prompt(&self) -> String {
        if self.search.is_open() {
            "search".into()
        } else {
            String::new()
        }
    }

    /// Move one step within the view, or in split mode within the tab
    /// while the tabs column has the keys. Text, directories, and an
    /// attached pane scroll a line up or down, and a quarter of their width
    /// sideways. An image pans, and a table steps through its columns
    /// sideways. The step moves the view whichever column has the keys.
    /// @param dir The direction to move.
    #[command(group = "View")]
    pub fn pan_view(&mut self, context: &mut dyn Context, dir: ScrollDirection) -> Result<()> {
        self.pan_view_by(context, dir)
    }

    /// Fit both listing columns to their widest entry, up to a third of the
    /// view each, or a half for the current listing in flat style or while
    /// a metadata column shows.
    #[command]
    pub fn autosize(&mut self, context: &mut dyn Context) -> Result<()> {
        self.set_sizing(context, WidthPolicy::Auto)
    }

    /// Restore listing columns of equal width.
    #[command]
    pub fn equalsize(&mut self, context: &mut dyn Context) -> Result<()> {
        self.set_sizing(context, WidthPolicy::Equal)
    }

    /// Show one, two, or three panes, and set the layout option. One pane
    /// is the view alone, which takes the keys. Two panes show the current
    /// listing and the view, and three add the parent listing, or in flat
    /// style the side pane. Two or three return to directory browsing from
    /// flat style, unless the host placed a side pane, and give the listing
    /// the keys after the view alone.
    /// @param count The number of panes: 1, 2, or 3.
    #[command]
    pub fn set_panes(&mut self, context: &mut dyn Context, count: u32) -> Result<()> {
        self.apply_pane_count(context, count)
    }

    /// Switch to `count` panes (`1`, `2`, or `3`), or toggle back to the
    /// previous column layout when already showing `count` panes.
    /// @param count The number of panes: 1, 2, or 3.
    #[command]
    pub fn toggle_panes(&mut self, context: &mut dyn Context, count: u32) -> Result<()> {
        self.toggle_pane_count(context, count)
    }

    /// Use a two-column recursive file list, or return to directory browsing.
    /// Flat lists show relative paths in ascending name order initially and
    /// respect the hidden-files setting. Files load on demand in bounded
    /// pages without a total listing limit. The UI retains at most 1,024 rows.
    /// Symlink directories are not traversed. Changes-only lists use the
    /// host's complete changed-path set. Flat style shows the host's side
    /// pane, when it placed one.
    /// @param active Whether to use the flat column style.
    #[command]
    pub fn set_flat(&mut self, context: &mut dyn Context, active: bool) -> Result<()> {
        self.set_flat_style(context, active)
    }

    /// Return whether the recursive flat column style is active.
    #[command]
    #[must_use]
    pub fn flat(&self) -> bool {
        self.flat.is_some()
    }

    /// Return the flat page state for automation.
    /// @return "off", "loading", "failed", "stalled", "ready" (more files),
    /// "complete", or "partial" (unreadable entries).
    #[command]
    #[must_use]
    pub fn flat_state(&self) -> String {
        self.flat_scan_state().into()
    }

    /// Return the number of columns that the layout shows, for automation.
    /// @return 1 while the view shows alone, and 2 or 3 otherwise.
    #[command]
    #[must_use]
    pub fn panes(&self) -> u32 {
        match self.pane_layout {
            PaneLayout::One => 1,
            PaneLayout::Two => 2,
            PaneLayout::Three => 3,
        }
    }

    /// Return the current column width policy for automation.
    #[command]
    #[must_use]
    pub fn sizing(&self) -> WidthPolicy {
        self.sizing
    }

    /// Show or hide one metadata column to the right of the current listing,
    /// as a live value of the metadata option.
    ///
    /// Turning on the first column that reads metadata reads what the
    /// listing skipped, so browsing pays for stats only while such a column
    /// shows. The git column shows the host's marks, so it reads none.
    pub fn set_column(
        &mut self,
        context: &mut dyn Context,
        column: Column,
        active: bool,
    ) -> Result<()> {
        self.write_options(context, move |options| {
            options.files.metadata.set(column, active);
        })
    }

    /// Return the active metadata columns for automation.
    /// @return Column names in display order, comma-separated, or "".
    #[command]
    #[must_use]
    pub fn columns(&self) -> String {
        self.view.columns.names()
    }

    /// Sort the current listing, showing the column the order reads.
    ///
    /// A new order sorts low to high. `natural` ranks directories first and
    /// then names, and `alphabetic` mixes directories into one name order.
    /// `size`, `modified`, and `created` show the matching metadata column
    /// while they sort, and naming the active one again flips the direction.
    /// @param order The order to sort in.
    #[command]
    pub fn set_order(&mut self, context: &mut dyn Context, order: Order) -> Result<()> {
        self.apply_order(context, order)
    }

    /// Show or hide dot entries in the listings.
    #[cfg(test)]
    pub(crate) fn toggle_dotfiles(&mut self, context: &mut dyn Context) -> Result<()> {
        self.write_options(context, |options| {
            options.files.hidden = !options.files.hidden;
        })
    }

    /// Return whether dot entries show, for automation.
    /// @return Whether dot entries show.
    #[command]
    #[must_use]
    pub fn dotfiles_shown(&self) -> bool {
        self.view.dotfiles
    }

    /// Show or hide line numbers in the text view.
    #[command(label = "Toggle line numbers", group = "View")]
    pub fn toggle_line_numbers(&mut self, context: &mut dyn Context) -> Result<()> {
        self.write_options(context, |options| {
            options.view.line_numbers = !options.view.line_numbers;
        })?;
        let state = if self.show_line_numbers() {
            "on"
        } else {
            "off"
        };
        context.notify(NoticePost::info(format!("Line numbers: {state}")))
    }

    /// Copy the path of the file that has the keys to the clipboard, with the
    /// user's home directory as `~`: the file of a reader the browser serves
    /// for a host, such as an audio editor's, or else the selected entry's,
    /// or else the current directory's.
    #[command(group = "Copy")]
    pub fn copy_path(&mut self, context: &mut dyn Context) -> Result<()> {
        self.copy_path_content(context)
    }

    /// Copy the file that has the keys to the clipboard, as
    /// [`Self::copy_path`] finds it: a text file's text, or an image as an
    /// image.
    #[command(group = "Copy")]
    pub fn copy_file(&mut self, context: &mut dyn Context) -> Result<()> {
        self.copy_file_content(context)
    }

    /// Copy the item selected in the view to the clipboard: the text
    /// selection of the Markdown reader that has the keys, the object or
    /// block its cursor marks, what an inspector selects, such as a table's
    /// cells, or the cell a table selects.
    #[command(group = "Copy", enabled = "item_status")]
    pub fn copy_item(&mut self, context: &mut dyn Context) -> Result<()> {
        self.copy_item_content(context)
    }

    /// Select in the view, so its navigation keys move the selection: the
    /// Markdown reader's objects, or a table's cells. Cancel ends it.
    #[command(group = "View", enabled = "interact_status")]
    pub fn interact(&mut self, context: &mut dyn Context) -> Result<()> {
        self.interact_content(context)
    }

    /// Return whether a table in the view selects a cell, for automation.
    /// @return Whether a cell is selected.
    #[command]
    pub fn table_interacting(&self, context: &dyn Context) -> Result<bool> {
        self.table_selects(context)
    }

    /// Return the text of the cell a table in the view selects, for
    /// automation.
    /// @return The cell's text, or nil without a selected cell.
    #[command]
    pub fn table_selected_text(&self, context: &dyn Context) -> Result<Option<String>> {
        self.table_cell_text(context)
    }

    /// Return whether the text view shows line numbers, for automation.
    /// @return Whether line numbers show.
    #[command]
    #[must_use]
    pub fn show_line_numbers(&self) -> bool {
        self.line_numbers != LineNumbers::None
    }

    /// Admit [`Self::copy_item`] while the view has the keys and the Markdown
    /// reader that has them has an item, or a table in it selects a cell.
    pub(crate) fn item_status(
        &self,
        context: &dyn ViewContext,
    ) -> Result<canopy::commands::CommandStatus> {
        let available = self.view_has_keys(context) && self.view_selects(context)?;
        Ok(if available {
            canopy::commands::CommandStatus::Enabled
        } else {
            canopy::commands::CommandStatus::Disabled("nothing selected in the view".into())
        })
    }

    /// Admit [`Self::interact`] while the view has the keys and shows a
    /// Markdown document or a table, so cancel can end what it starts.
    #[expect(clippy::unnecessary_wraps, reason = "an enabled hook returns a result")]
    fn interact_status(
        &self,
        context: &dyn ViewContext,
    ) -> Result<canopy::commands::CommandStatus> {
        let attached_strip = self
            .tabs_pane()
            .filter(|_| self.tabs_have_keys(context))
            .or_else(|| {
                (self.view_pane == ViewPane::Attached && self.view_has_keys(context))
                    .then(|| self.shown_attached())
                    .flatten()
            })
            .is_some_and(|pane| context.typed_id::<FilmstripPane>(pane.node).is_ok());
        let selects = attached_strip
            || (self.view_has_keys(context)
                && matches!(
                    self.view_pane,
                    ViewPane::Markdown | ViewPane::Table | ViewPane::Strip
                ));
        Ok(if selects {
            canopy::commands::CommandStatus::Enabled
        } else {
            canopy::commands::CommandStatus::Disabled("nothing to select in the view".into())
        })
    }

    /// Return the view that shows, or "" when no view applies to the
    /// selected entry.
    /// @return A view name, such as "pretty" or "raw".
    #[command]
    #[must_use]
    pub fn view(&self) -> String {
        self.view_shown
            .map_or_else(String::new, |view| view.name().into())
    }

    /// Return the views that apply to the selected entry, in the view order.
    /// @return View names, such as `{ "pretty", "raw" }`.
    #[command]
    #[must_use]
    pub fn views(&self) -> Vec<String> {
        self.ordered_views()
            .into_iter()
            .map(|view| view.name().to_owned())
            .collect()
    }

    /// Return whether the view shows what it loads for the selected entry:
    /// false from the selection of an image until its pixels or its failure
    /// show, and true for every other view. Markdown has its own readiness.
    #[command]
    #[must_use]
    pub fn view_ready(&self) -> bool {
        !self.awaiting_viewport && !self.images.loading()
    }

    /// Pick `view` ahead of the view order wherever it applies, or clear the
    /// pick with nil. The host clears it as a mode starts.
    /// @param view A view name, such as "raw", or nil.
    #[command]
    pub fn pick_view(&mut self, context: &mut dyn Context, view: Option<String>) -> Result<()> {
        let pick = view
            .map(|name| {
                View::from_name(&name)
                    .ok_or_else(|| Error::Invalid(format!("unknown view: {name}")))
            })
            .transpose()?;
        self.set_view_pick(context, pick)
    }

    /// Open the view switcher, which lists the views that apply to the
    /// selected entry and picks one.
    #[command(group = "View")]
    pub fn view_switcher(&mut self, context: &mut dyn Context) -> Result<()> {
        self.open_switcher(context)
    }

    /// Pick the view after the one that shows, among those that apply, and
    /// wrap.
    #[command(group = "View")]
    pub fn next_view(&mut self, context: &mut dyn Context) -> Result<()> {
        self.step_view(context)
    }

    /// Toggle soft wrapping for file text and Markdown Source.
    #[cfg(test)]
    pub(crate) fn toggle_wrap(&mut self, context: &mut dyn Context) -> Result<()> {
        self.write_options(context, |options| options.view.wrap = !options.view.wrap)
    }

    /// Return whether file text and Markdown Source wrap.
    #[command]
    #[must_use]
    pub fn source_wrapped(&self) -> bool {
        self.source_wrap == canopy_widgets::editor::WrapMode::Soft
    }

    /// Center the text view and the directory view, each as a column
    /// as wide as its widest line, or fill the pane again. The rows stay
    /// left-justified in the column, and a view wider than the pane fills
    /// it as before.
    #[cfg(test)]
    pub(crate) fn toggle_centered(&mut self, context: &mut dyn Context) -> Result<()> {
        self.write_options(context, |options| {
            options.view.centered = !options.view.centered;
        })
    }

    /// Return whether the views sit as centered columns, for automation.
    /// @return True while centered mode is on.
    #[command]
    #[must_use]
    pub fn centered(&self) -> bool {
        self.centered
    }

    /// Return the sort direction, for automation.
    #[command]
    #[must_use]
    pub fn direction(&self) -> SortDirection {
        self.view.direction
    }

    /// Return the current listing order, for automation.
    #[command]
    #[must_use]
    pub fn order(&self) -> Order {
        self.view.order
    }

    /// Return the selected entry name for automation.
    /// @return The entry name, a root-relative path during find, or an empty
    /// string when the active listing has no selection.
    #[command]
    #[must_use]
    pub fn selected_name(&self) -> String {
        self.selected_row()
            .map_or_default(|entry| entry.name.clone())
    }

    /// Return the current directory's basename for automation.
    /// @return The basename, or the full root path when browsing a root.
    #[command]
    #[must_use]
    pub fn current_name(&self) -> String {
        path::file_name(&self.current_dir)
    }

    /// Return the generation of the listed directory, for hosts.
    ///
    /// The counter changes when the browser lists another directory. A host
    /// uses it to discard work that belongs to a directory the browser left.
    /// @return The generation, which starts at zero.
    #[command]
    #[must_use]
    pub fn location_generation(&self) -> u64 {
        self.location_generation
    }

    /// Return how many times a move of the user's own selected an entry of
    /// the listing: a key, a click, a name, or a find result. A listing that
    /// loads, restarts, lists another directory, or gives way to a neighbour
    /// of a gone entry selects without a count, so a host can tell the
    /// user's pick from the listing's own.
    /// @return The count, which starts at zero.
    #[command]
    #[must_use]
    pub fn selection_moves(&self) -> u64 {
        self.selection_moves
    }

    /// Return the scroll offset of the view pane that shows, for automation.
    ///
    /// The offset comes from the visible pane's layout, so it
    /// counts scrolling by keys, the wheel, and the divider thumb. A search
    /// or selection reveal moves it once layout settles. A directory view
    /// and an attached pane report their own offsets, and an image view
    /// reports 0.
    /// @return The zero-based offset in display rows.
    #[command]
    #[must_use]
    pub fn view_offset(&self, context: &dyn Context) -> usize {
        self.active_view_offset(context)
    }

    /// Return whether the view has the navigation keys, for automation.
    ///
    /// Focus on or inside the view region gives them, including focus in
    /// the search field or in an attached terminal.
    /// @return True while the view has them, beside the listings or
    /// filling the browser.
    #[command]
    #[must_use]
    pub fn view_focused(&self, context: &dyn Context) -> bool {
        self.view_has_keys(context)
    }

    /// Return the syntax the view is highlighting, for automation.
    /// @return A syntax name such as "Rust", or "" when nothing is highlighted.
    #[command]
    #[must_use]
    pub fn view_syntax(&self) -> String {
        self.view_syntax.clone()
    }

    /// Read the current directory again, keeping the selection.
    ///
    /// A host calls this after it changes a directory. The selection stays on
    /// its entry by name. When
    /// that entry is gone the selection keeps its row, so the entry after a
    /// removed one takes its place. A directory that cannot be read leaves the
    /// browser as it was.
    /// During find, refresh restarts the query and clears its old results.
    #[command]
    pub fn refresh(&mut self, context: &mut dyn Context) -> Result<()> {
        // A watch the host lost starts again on the next poll.
        self.renew_watches();
        // The poll that starts them runs even when the directory has gone.
        let refreshed = self.refresh_current(context);
        context.request_poll()?;
        refreshed
    }
}

impl Widget for FileSelect {
    fn layout(&self) -> Layout {
        Layout::fill().direction(Direction::Stack)
    }

    fn render(&mut self, render: &mut Render, context: &dyn ViewContext) -> Result<()> {
        render.push_layer("file_select");
        let area = context.view().view_rect_local();
        render.fill("background", area, ' ')?;
        if self.fixed_file.is_some() {
            let focused = self.view_has_keys(context);
            if self.embedded_focus != focused {
                self.embedded_focus = focused;
                self.wake_host();
            }
            return Ok(());
        }
        if area.w == 0 || area.h == 0 {
            return Ok(());
        }
        let header = area.line(0);
        render.fill("header", Rect::new(area.tl.x, area.tl.y, area.w, 1), ' ')?;
        let badge = if self.header_badge.is_empty() {
            String::new()
        } else {
            format!(" {} ", self.header_badge)
        };
        let badge_width = text::width(&badge).min(area.w);
        if badge_width > 0 {
            render.text(
                "header/badge",
                Line::new(header.tl.x, header.tl.y, badge_width),
                &badge,
            )?;
        }
        let path_width = area.w - badge_width;
        let (header_path, links) = self.header_path();
        let mut x = header.tl.x.saturating_add(badge_width);
        let mut left = path_width;
        // The name and the crossed links keep the path's background, and
        // take the accent and the link colour.
        for (run, style) in path::header_spans(&header_path, &links, path_width) {
            if left == 0 {
                break;
            }
            let style = match style {
                path::HeaderStyle::Path => "header",
                path::HeaderStyle::Link => "header/link",
                path::HeaderStyle::Name => "header/name",
            };
            render.text(style, Line::new(x, header.tl.y, left), &run)?;
            let width = text::width(&run).min(left);
            x = x.saturating_add(width);
            left -= width;
        }
        Ok(())
    }

    fn on_mount(&mut self, context: &mut dyn Context) -> Result<()> {
        mount::on_mount(self, context)
    }

    fn status(&self, context: &dyn ViewContext) -> Vec<StatusItem> {
        if self.fixed_file.is_some() {
            return Vec::new();
        }
        self.status_items(context)
    }

    fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
        self.fixed_file.is_none()
    }

    fn on_event(&mut self, event: &Event, context: &mut dyn Context) -> Result<EventOutcome> {
        let Event::Mouse(mouse) = event else {
            return Ok(EventOutcome::Ignore);
        };
        self.flat_scroll_input(context, *mouse)?;
        let taken = self.click_selection(context, *mouse)? || self.click_view(context, *mouse)?;
        Ok(EventOutcome::from_handled(taken))
    }

    fn accepts_key(&self, key: Key, context: &dyn ViewContext) -> bool {
        // The browser handles its own keys only when it has focus; a child
        // that declines a key lets application bindings see it.
        self.find_command(key, context).is_some()
    }

    fn on_key(&mut self, key: Key, context: &mut dyn Context) -> Result<()> {
        match self.find_command(key, context) {
            Some(command) => self.run_find(command, context),
            None => Ok(()),
        }
    }

    fn accepts_intent(&self, intent: Intent, context: &dyn ViewContext) -> bool {
        // The browser is the clear consumer only while find, a view query, a
        // live listing option, or a listing overlay is live outside a field.
        // It declines
        // during ordinary browsing. Arrows move the central selection, and
        // also move through find results from the field or results pane.
        (intent == CLEAR_INTENT && self.resettable())
            || self.selection_step(intent, context).is_some()
    }

    fn on_intent(&mut self, intent: Intent, context: &mut dyn Context) -> Result<()> {
        if let Some(delta) = self.selection_step(intent, context) {
            self.select_by(context, delta)
        } else if intent == CLEAR_INTENT && self.resettable() {
            self.reset_baseline(context)
        } else {
            Ok(())
        }
    }

    fn poll(&mut self, context: &mut dyn Context) -> Result<Option<Duration>> {
        if self.fixed_file.is_some() {
            if self.awaiting_viewport
                && context
                    .view_of(self.nodes()?.region)
                    .is_some_and(|view| !view.is_empty())
            {
                self.show_selected_view(context)?;
            }
            self.poll_search(context)?;
            self.poll_preview_links(context)?;
            let images = self.poll_images(context)?;
            self.apply_pending_view(context)?;
            return Ok(images);
        }
        self.poll_keys(context)?;
        let directories = self.poll_directories(context)?;
        let find = self.poll_find(context)?;
        let flat = self.poll_flat(context)?;
        let view = self.poll_view(context)?;
        // Each step above can change the view that an image result must
        // still match, so the results apply after them.
        let images = self.poll_images(context)?;
        self.poll_markdown(context)?;
        // A scroll of a spanning pane polls the browser, by any route.
        self.follow_span(context)?;
        Ok(directories
            .into_iter()
            .chain(find)
            .chain(flat)
            .chain(view)
            .chain(images)
            .min())
    }

    fn on_unmount(&mut self, _context: &mut dyn Context) {
        self.cancel_find();
        self.finder = None;
        self.leave_flat();
        self.view_watch = None;
        self.images = view_loader::Images::default();
    }
}

impl Register for FileSelect {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        <canopy_markdown::Markdown as Register>::register(setup)?;
        <TableReader as Register>::register(setup)?;
        <ImageView as Register>::register(setup)?;
        <AnimatedImagePane as Register>::register(setup)?;
        <VideoPlayerPane as Register>::register(setup)?;
        <canopy_widgets::Columns as Register>::register(setup)?;
        <canopy_widgets::Editor as Register>::register(setup)?;
        // The search bar and the find field are inputs, which also install
        // the clear intent that the browser accepts.
        <canopy_widgets::Input as Register>::register(setup)?;
        <canopy_widgets::SearchBar as Register>::register(setup)?;
        // The view switcher is a stock menu.
        <Menu as Register>::register(setup)?;
        setup.widget_styles(style::styles);
        setup.register_default_bindings("file_select", VIEW_BINDINGS)
    }
}

#[cfg(test)]
mod tests {
    use canopy::{geom::Point, input::mouse, testing::harness::Harness, text::Span};
    use tempfile::tempdir;

    use super::*;
    use crate::test_support::{browser, colors_of, column_of, mouse_at, numbered_browser};

    /// Set the browser's line below the header to plain runs and render.
    fn set_subheader(harness: &mut Harness, leading: &str, trailing: &str) -> anyhow::Result<()> {
        let line = |text: &str| {
            if text.is_empty() {
                SpanLine::new()
            } else {
                Span::plain(text.to_owned()).into()
            }
        };
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_subheader(context, line(leading), line(trailing))
        })?;
        harness.render()?;
        Ok(())
    }

    /// Return the first screen row that shows `text`.
    fn row_of(harness: &Harness, text: &str) -> Option<usize> {
        harness
            .tbuf()
            .lines()
            .iter()
            .position(|line| line.contains(text))
    }

    #[test]
    fn the_subheader_takes_a_row_below_the_header_only_while_it_holds_runs() -> anyhow::Result<()> {
        let (_root, mut harness) = numbered_browser(5, 40, 10)?;
        let first = row_of(&harness, "file-001").expect("a listed file");
        set_subheader(&mut harness, "HEAD → worktree", "main MERGING")?;
        let line = harness.tbuf().lines()[1].clone();
        assert!(line.starts_with("HEAD → worktree"), "{line:?}");
        assert!(line.trim_end().ends_with("main MERGING"), "{line:?}");
        assert_eq!(
            row_of(&harness, "file-001"),
            Some(first + 1),
            "the panes move down one row"
        );
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.subheader_text()),
            ("HEAD → worktree".to_owned(), "main MERGING".to_owned())
        );

        // Mouse rows follow the panes below the line.
        let row = row_of(&harness, "file-003").expect("a listed file");
        let column = column_of(&harness, "file-003").expect("a listed file");
        mouse_at(
            &mut harness,
            mouse::Action::Down,
            i32::try_from(column)?,
            i32::try_from(row)?,
        )?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.selected_name()),
            "file-003.txt"
        );

        set_subheader(&mut harness, "", "")?;
        assert_eq!(
            row_of(&harness, "file-001"),
            Some(first),
            "an empty line hides"
        );
        Ok(())
    }

    #[test]
    fn a_narrow_subheader_keeps_its_trailing_runs() -> anyhow::Result<()> {
        let (_root, mut harness) = numbered_browser(5, 24, 10)?;
        set_subheader(&mut harness, "a long comparison label", "main MERGING")?;
        assert_eq!(harness.tbuf().lines()[1], "a long comp main MERGING");
        set_subheader(&mut harness, "", "main MERGING")?;
        assert_eq!(harness.tbuf().lines()[1].trim_start(), "main MERGING");
        Ok(())
    }

    #[test]
    fn the_subheader_stays_over_the_view_alone() -> anyhow::Result<()> {
        let (_root, mut harness) = numbered_browser(5, 40, 10)?;
        set_subheader(&mut harness, "HEAD → worktree", "")?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.enter_view(context)
        })?;
        harness.render()?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.panes()),
            1
        );
        assert!(
            harness.tbuf().lines()[1].starts_with("HEAD → worktree"),
            "{:?}",
            harness.tbuf().lines()[1]
        );
        Ok(())
    }

    #[test]
    fn the_header_sets_the_name_apart_from_its_path() -> anyhow::Result<()> {
        let root = tempdir()?;
        let browsed = root.path().join("browse");
        fs::create_dir(&browsed)?;
        let mut harness = browser(&browsed, 200, 6)?;
        harness.render()?;

        // The header is the first line, so it holds the first "browse".
        let (name_color, name_background) =
            colors_of(&harness, "browse").expect("the header names it");
        let lead = harness
            .buf()
            .get(Point { x: 1, y: 0 })
            .expect("the header renders");
        assert_ne!(
            name_color, lead.style.fg,
            "the name stands out from its path"
        );
        assert_eq!(
            name_background, lead.style.bg,
            "the name shares the bar's background"
        );
        Ok(())
    }
}
