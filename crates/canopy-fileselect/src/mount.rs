//! The browser's panes and how they are built when it mounts.

use std::sync::Arc;

use canopy::{
    Context, NodeId, TypedId, Widget,
    error::Result,
    layout::{Edges, LayoutOverride},
    runtime::PollLifetime,
};
use canopy_markdown::host::EventKind;
use canopy_widgets::{
    BoxGlyphs, Columns, Container, Editor, ImageView, KeyHint, Menu, Pane, PaneKeys, Root,
    SearchBar, SearchProgress, StatusBar, StatusLine, TabBar, TableReader, table::TableData,
};

use crate::{
    FileSelect,
    animated_pane::AnimatedImagePane,
    column_metadata::MetadataHeadings,
    find,
    host::Subheader,
    listing::{ListingColumn, Role},
    paged_pane::PagedImagePane,
    search,
    strip_pane::FilmstripPane,
};

/// The browser's panes.
#[derive(Clone, Copy)]
pub(crate) struct Nodes {
    /// The browser itself.
    pub(crate) root: NodeId,
    /// The host's line below the header, hidden while it holds no runs.
    pub(crate) subheader: NodeId,
    /// The row of the panes, whose frame boxes each of them.
    pub(crate) columns: NodeId,
    /// The region that holds the host's side pane, left of the flat
    /// listing, and takes focus while that pane has the keys.
    pub(crate) side: NodeId,
    /// Frame that holds the host's side pane and paints its ground.
    pub(crate) side_frame: NodeId,
    /// Parent directory listing.
    pub(crate) parent: NodeId,
    /// Current directory listing.
    pub(crate) current: NodeId,
    /// Find pane and its fixed field, headings, results, and status.
    pub(crate) find: NodeId,
    pub(crate) find_field: NodeId,
    pub(crate) find_headings: NodeId,
    pub(crate) find_results: NodeId,
    pub(crate) find_status: NodeId,
    /// The view region, which holds every view pane and takes focus
    /// while the view has the keys.
    pub(crate) region: NodeId,
    /// The bar of the tabs a host added, above the view panes, which shows
    /// while a persistent tab is open, outside split mode.
    pub(crate) tab_bar: NodeId,
    /// The region right of the view that holds the persistent tabs in split
    /// mode, and takes focus while they have the keys.
    pub(crate) tabs_region: NodeId,
    /// The bar of the persistent tabs above the tabs region's panes.
    pub(crate) tabs_bar: NodeId,
    /// Frame that holds the persistent tabs' panes in split mode.
    pub(crate) tabs_attached: NodeId,
    /// The fixed search bar that the view panes share.
    pub(crate) search_bar: TypedId<SearchBar>,
    /// The field of the search bar, which takes focus while a search is
    /// open.
    pub(crate) search_field: NodeId,
    /// Frame that holds the text view.
    pub(crate) view_frame: NodeId,
    /// Text view.
    pub(crate) view: NodeId,
    /// Frame that holds the Markdown reader and gives it the focus layer.
    pub(crate) markdown_frame: NodeId,
    /// Shared terminal Markdown reader.
    pub(crate) markdown: NodeId,
    /// Frame that holds the table reader.
    pub(crate) table_frame: NodeId,
    /// Table reader, for delimited files such as CSV.
    pub(crate) table: NodeId,
    /// Directory view.
    pub(crate) listing: NodeId,
    /// Frame that holds the image view and gives it the focus layer.
    pub(crate) image_frame: NodeId,
    /// Image view.
    pub(crate) image: NodeId,
    /// Frame that holds the animated image viewer (GIF, WebP).
    pub(crate) animated_frame: NodeId,
    /// Animated image viewer.
    pub(crate) animated: NodeId,
    /// Frame that holds the paged visual viewer (PDF, comics, etc.).
    pub(crate) paged_frame: NodeId,
    /// Paged visual document viewer.
    pub(crate) paged: NodeId,
    /// Frame that holds the multi-frame contact sheet (videos, etc.).
    pub(crate) strip_frame: NodeId,
    /// Multi-frame contact sheet viewer.
    pub(crate) strip: NodeId,
    /// Frame that holds the panes a host attaches and paints their ground.
    pub(crate) attached: NodeId,
}

/// Build the bar of the tabs in `region`. A click on a tab selects it
/// through the browser of `context`: by its number among every tab in the
/// view region, and among the persistent tabs in the tabs region.
fn make_tab_bar(context: &dyn Context, region: NodeId, persistent: bool) -> TabBar {
    let select = if persistent {
        FileSelect::callback_select_column_tab(context)
    } else {
        FileSelect::callback_select_tab(context)
    };
    TabBar::new().with_scope(region).with_on_select(select)
}

/// Construct the frame named `layer` of a view pane in `region`. It paints the
/// pane's ground, in the focus ground while focus is in the region. A view may
/// paint only the rows that hold text, as the editor and a diff view do, so
/// the frame fills the pane below them.
fn frame(layer: &'static str, region: NodeId) -> Pane {
    Pane::new(layer).with_keys(PaneKeys::Within(region))
}

/// Construct the shared reader with the browser's host policy, in a frame in
/// `region`, and serve it. Return the frame and the reader.
fn mount_markdown(
    fs: &mut FileSelect,
    context: &mut dyn Context,
    region: NodeId,
) -> Result<(NodeId, NodeId)> {
    let options = canopy_markdown::MarkdownOptions {
        initial_view: canopy_markdown::ViewType::Rendered,
        external_search: true,
        // The footer line shows what matters of the reader's state.
        status_row: false,
        ..fs.reader_options()
    };
    let mut reader = canopy_markdown::Markdown::new(String::new(), options)?;
    // An attachment forwards local links to its host. It never asks the
    // filesystem for a resource.
    let kinds: &[EventKind] = if fs.fixed_file.is_some() {
        &[EventKind::Follow]
    } else {
        &[EventKind::Follow, EventKind::Resource, EventKind::Jump]
    };
    let wake = context.wake_handle(PollLifetime::Node)?;
    fs.reader_events = Some(reader.serve(kinds, wake));
    // The reader paints its own ground, so the frame's focus layer reaches
    // it through the style rules alone.
    let frame = context.add_child(region, frame("markdown_pane", region))?;
    let node = context.add_child(frame, reader)?;
    context.set_layout_override(node, LayoutOverride::fill())?;
    Ok((frame.into(), node.into()))
}

/// Build the region and frame of the host's side pane in `columns`, hidden.
///
/// The side pane leads the row in flat style, where no parent listing
/// shows. Its region holds focus while the pane has the keys.
fn mount_side(context: &mut dyn Context, columns: NodeId) -> Result<(NodeId, NodeId)> {
    let side = context.add_child(
        columns,
        Container::column().with_focusable(true).named("side"),
    )?;
    context.set_hidden(side, true)?;
    let frame = context.add_child(side, frame("side_pane", side.into()))?;
    Ok((side.into(), frame.into()))
}

/// Build the body that stacks the panes above the footer bar, the host's
/// line below the header, and the row of panes. Return the body, the line,
/// and the row.
fn mount_body(
    context: &mut dyn Context,
    root: NodeId,
    embedded: bool,
) -> Result<(NodeId, NodeId, NodeId)> {
    // The body stacks the panes above the footer bar.
    let body = context.add_child(root, Container::column().named("body"))?;
    // The body leaves its top row to this widget, which draws the header
    // there. The host's line below the header leads the body, and the
    // footer bar closes it.
    if !embedded {
        context.set_layout_override(body, LayoutOverride::new().padding(Edges::new(1, 0, 0, 0)))?;
    }
    let subheader = context.add_child(body, StatusBar::new().with_left(Subheader::new(root)))?;
    context.set_hidden(subheader, true)?;
    // The frame boxes each pane and marks the one with the keys, whatever
    // the pane paints inside it.
    let columns = if embedded {
        let row = context.add_child(body, Columns::new())?;
        context.set_layout_override(row, LayoutOverride::new().padding(Edges::all(0)))?;
        row
    } else {
        context.add_child(
            body,
            Columns::new().with_frame(BoxGlyphs::ROUND, BoxGlyphs::ROUND),
        )?
    };
    Ok((body.into(), subheader.into(), columns.into()))
}

/// Media preview panes mounted inside the view region.
struct MediaNodes {
    image_frame: NodeId,
    image: NodeId,
    animated_frame: NodeId,
    animated: NodeId,
    paged_frame: NodeId,
    paged: NodeId,
    strip_frame: NodeId,
    strip: NodeId,
}

/// Mount the media preview panes (image, animated image, paged visual document,
/// and contact sheet strip) inside `region`.
fn mount_media_panes(
    context: &mut dyn Context,
    region: NodeId,
    animate_images: bool,
) -> Result<MediaNodes> {
    let image_frame = context.add_child(region, frame("image_pane", region))?;
    let image = context.add_child(image_frame, ImageView::empty())?;
    let animated_frame = context.add_child(region, frame("animated_pane", region))?;
    let animated = context.add_child(animated_frame, AnimatedImagePane::new())?;
    context.with_widget_mut(animated, |pane: &mut AnimatedImagePane, ctx| {
        pane.set_autoplay(ctx, animate_images)
    })?;
    let paged_frame = context.add_child(region, frame("paged_pane", region))?;
    let paged = context.add_child(paged_frame, PagedImagePane::new())?;
    let strip_frame = context.add_child(region, frame("strip_pane", region))?;
    let strip = context.add_child(strip_frame, FilmstripPane::new().with_focusable(true))?;
    Ok(MediaNodes {
        image_frame: image_frame.into(),
        image: image.into(),
        animated_frame: animated_frame.into(),
        animated: animated.into(),
        paged_frame: paged_frame.into(),
        paged: paged.into(),
        strip_frame: strip_frame.into(),
        strip: strip.into(),
    })
}

/// Build the persistent-tabs region of split mode beside the view.
fn mount_tabs_region(
    context: &mut dyn Context,
    columns: NodeId,
) -> Result<(NodeId, NodeId, NodeId)> {
    let tabs_region = context.add_child(
        columns,
        Container::column().with_focusable(true).named("tabs"),
    )?;
    context.set_layout_override(tabs_region, LayoutOverride::fill())?;
    context.set_hidden(tabs_region, true)?;
    let column_bar =
        context.add_child(tabs_region, make_tab_bar(context, tabs_region.into(), true))?;
    let tabs_attached =
        context.add_child(tabs_region, frame("attached_pane", tabs_region.into()))?;
    Ok((tabs_region.into(), column_bar.into(), tabs_attached.into()))
}

/// Build the browser's panes, the first time it mounts.
pub(crate) fn on_mount(fs: &mut FileSelect, context: &mut dyn Context) -> Result<()> {
    let root = context.node_id();
    let (body, subheader, columns) = mount_body(context, root, fs.fixed_file.is_some())?;
    let (side, side_frame) = mount_side(context, columns)?;
    let parent = context.add_child(columns, ListingColumn::new(Role::Parent))?;
    let current = ListingColumn::new(Role::Current);
    let find_results = current.alternate(Role::Find);
    let current = context.add_child(columns, current)?;
    let find = context.add_child(columns, Container::column().named("find"))?;
    let find_field = context.add_child(find, find::find_field(context))?;
    // The headings repeat the current listing's columns below the field.
    let find_headings = context.add_child(find, MetadataHeadings::new())?;
    context.set_hidden(find_headings, true)?;
    let find_results = context.add_child(find, find_results)?;
    // The current listing and the find results have the keys while the
    // frame marks their pane.
    for column in [NodeId::from(current), NodeId::from(find_results)] {
        context.update(column, |column: &mut ListingColumn| {
            column.set_keys(PaneKeys::Marked);
        })?;
    }
    // The frame marks the listing side while focus stays on the browser
    // root.
    context.update(columns, |row: &mut Columns| {
        row.set_home(vec![current.into(), find.into()]);
    })?;
    let find_status = context.add_child(find, SearchProgress::new().named("find_status"))?;
    // The view's panes share one region, which holds focus while the
    // view has the keys, so a pane swap never moves focus. Key bindings
    // scope to the region by its name.
    let region = context.add_child(
        columns,
        Container::column().with_focusable(true).named("view"),
    )?;
    context.set_layout_override(region, LayoutOverride::fill())?;
    // The tab bar tops the region, so it stays put while its tabs swap the
    // panes below.
    let tab_bar = context.add_child(region, make_tab_bar(context, region.into(), false))?;
    context.set_hidden(tab_bar, true)?;
    // The view panes share a fixed search bar above them, so both file
    // text and attached diffs can use it.
    let search_bar = context.add_child(region, search::search_bar(context))?;
    let search_field = context.with_widget(search_bar, |bar: &SearchBar| bar.field())?;
    let view_frame = context.add_child(region, frame("view_text", region.into()))?;
    let view = context.add_child(view_frame, Editor::new("", fs.view_config()))?;
    context.set_layout_override(view, LayoutOverride::fill())?;
    let (markdown_frame, markdown) = mount_markdown(fs, context, region.into())?;
    let table_frame = context.add_child(region, frame("table_pane", region.into()))?;
    let empty = TableData::new("", 0, Vec::new(), Vec::new())?;
    let table = context.add_child(table_frame, TableReader::new(Arc::new(empty)))?;
    context.set_layout_override(table, LayoutOverride::fill())?;
    let listing = context.add_child(
        region,
        ListingColumn::new(Role::View).with_keys(PaneKeys::Within(region.into())),
    )?;
    // The media panes blend transparent images over their frame grounds.
    let media = mount_media_panes(context, region.into(), fs.animate_images)?;
    // The panes a host attaches share one frame, which shows while one of
    // them takes the view's place.
    let attached = context.add_child(region, frame("attached_pane", region.into()))?;
    // Split mode shows the persistent tabs in a region of their own, right
    // of the view, with a bar and a frame of their own.
    let (tabs_region, column_bar, tabs_attached) = mount_tabs_region(context, columns)?;
    fs.nodes = Some(Nodes {
        root,
        subheader,
        columns,
        side,
        side_frame,
        parent: parent.into(),
        current: current.into(),
        find: find.into(),
        find_field: find_field.into(),
        find_headings: find_headings.into(),
        find_results: find_results.into(),
        find_status: find_status.into(),
        region: region.into(),
        tab_bar: tab_bar.into(),
        tabs_region,
        tabs_bar: column_bar,
        tabs_attached,
        search_bar,
        search_field: search_field.into(),
        view_frame: view_frame.into(),
        view: view.into(),
        markdown_frame,
        markdown,
        table_frame: table_frame.into(),
        table: table.into(),
        listing: listing.into(),
        image_frame: media.image_frame,
        image: media.image,
        animated_frame: media.animated_frame,
        animated: media.animated,
        paged_frame: media.paged_frame,
        paged: media.paged,
        strip_frame: media.strip_frame,
        strip: media.strip,
        attached: attached.into(),
    });
    finish_mount(fs, context, body)
}

/// Show the selected file after all panes exist. Only a browser takes
/// the keys and draws a footer.
fn finish_mount(fs: &mut FileSelect, context: &mut dyn Context, body: NodeId) -> Result<()> {
    let nodes = fs.nodes()?;
    // The view switcher opens as a modal over the view.
    fs.switcher = Some(context.add_modal(Menu::new())?);
    if fs.fixed_file.is_some() {
        for column in [nodes.parent, nodes.current, nodes.find] {
            context.set_hidden(column, true)?;
        }
        fs.sync_centered(context)?;
        fs.show_selected_view(context)?;
        return fs.subscribe_options(context);
    }
    context.add_child(
        body,
        StatusBar::new()
            .with_left(StatusLine::new().with_source(nodes.root).with_margin(2))
            .with_right(KeyHint::for_command(Root::call_toggle_help(), "help")),
    )?;
    fs.sync_subheader(context)?;
    // The options can differ from the defaults before the browser mounts,
    // so its columns, layout, and centering show them from the start.
    fs.apply_columns(context)?;
    // A layout of the view alone hides the current listing from the start.
    fs.sync_layout(context)?;
    fs.sync_centered(context)?;
    fs.sync_panes(context)?;
    fs.subscribe_options(context)?;
    fs.focus_listing(context)
}
