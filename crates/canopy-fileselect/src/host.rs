//! The footer, the host's line below the header, and the panes a host
//! attaches: the panes of the views it provides, and its tabs.
//!
//! # Tabs, split, and cover
//!
//! The browser records each attached pane in one place: a persistent tab,
//! the cover, or a provided view. The records and the tree agree after
//! every operation, and `check_attached` states the invariants.
//!
//! | Record | Invariant |
//! | --- | --- |
//! | `Tabs::active` | at most the tab count; in split mode with a tab, at least 1 |
//! | `Tabs::last` | in `1..=count` while a tab is open, else 0 |
//! | tab panes | distinct, and attached to the frame of the current mode |
//! | cover | no tab; attached to the view region's frame |
//! | provided views | attached to the view region's frame; a withdrawn view never shows |
//! | edited marks | name attached panes only |
//!
//! | Operation | Tree effects, in order | Then the records | On an error |
//! | --- | --- | --- | --- |
//! | `add_tab` | attach, fill | push, bring forward | roll back; pane detached |
//! | `remove_tab` | detach | remove, shift `active` and `last` | roll back; tab stays attached |
//! | `cover_view` | attach, fill, detach the replaced cover | replace the cover | roll back; old cover stays |
//! | `uncover_view` | detach | drop the cover and its mark | roll back; cover stays |
//!
//! A rollback restores the records from before the operation, then makes
//! the tree follow them as far as it can, and returns the first error.
//!
//! # Followed links
//!
//! A local link that a reader follows waits for the link worker, which
//! finds where it leads. The reply moves the browser only while the follow
//! still stands:
//!
//! | Check | Fails when | Outcome |
//! | --- | --- | --- |
//! | the reader is served | a hosted reader was released | refused |
//! | same epoch | the document was replaced or edited | refused |
//! | the view's reader owns the view | another file, pane, or tab shows | refused |
//! | the target resolves | nothing has the name | missing |

use std::{
    fs, iter,
    path::{Path, PathBuf},
};

use canopy::{
    Context, NodeId, TypedId, ViewContext, Widget,
    error::Result,
    geom::Line,
    layout::{Layout, LayoutOverride},
    render::Render,
    runtime::{NodeWakeHandle, NoticePost, PollLifetime},
    status::StatusItem,
    text::{SpanLine, Truncate},
};
use canopy_markdown::{
    Markdown,
    host::{EventKind, ReaderEvent, Reply},
};
use canopy_widgets::Columns;

use crate::{
    FileSelect,
    entry::DIRECTORY_ENTRY_LIMIT,
    path::display_path,
    span,
    view_pane::ViewPane,
    views::{self, View},
};

/// Footer text for an attached pane, which the host writes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaneFooter {
    /// Footer shown while the pane has the keyboard.
    pub focused: String,
    /// Footer shown while the browser has the keyboard.
    pub unfocused: String,
}

/// How an attached pane takes the navigation keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneKeys {
    /// The pane takes the keys itself, as a terminal does. Focus goes into
    /// the pane whenever the view has the keys.
    Own,
    /// The view keys move the pane, as they scroll a diff view. Focus
    /// stays on the view region.
    View,
}

/// Navigation and edit reporting for one attachment. A pane which can
/// report edits reserves its caption even before the first change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaneOptions {
    /// Route navigation keys to the pane or to the view.
    pub keys: PaneKeys,
    /// Keep room for the unsaved changes label while the pane is visible.
    pub reports_edits: bool,
}

impl From<PaneKeys> for PaneOptions {
    fn from(keys: PaneKeys) -> Self {
        Self {
            keys,
            reports_edits: false,
        }
    }
}

impl PaneKeys {
    /// Attach an editor without changing how its navigation keys are routed.
    #[must_use]
    pub fn with_edit_tracking(self) -> PaneOptions {
        PaneOptions {
            keys: self,
            reports_edits: true,
        }
    }
}

/// Label of the first tab, which shows the view.
const VIEW_TAB: &str = "view";
/// The mark after the label of a tab whose pane holds unsaved changes.
const EDITED_MARK: &str = "●";
/// The label on the frame of a column whose pane holds unsaved changes.
const EDITED_LABEL: &str = "● edited";
/// The style of [`EDITED_LABEL`].
const EDITED_STYLE: &str = "columns/edited";
/// The style of the path that titles the tabs region.
const TITLE_STYLE: &str = "columns/title";

/// What the view shows, for a host that keeps a view of its own of the same
/// entry, such as a pinned view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewContent {
    /// Text: a file's text, raw Markdown among it, or a message.
    Text,
    /// Rendered Markdown (an editable `.md` document).
    Markdown,
    /// A read-only document extracted to Markdown by a registered preview
    /// handler (such as EPUB or DOCX).
    PreviewMarkdown,
    /// A delimited file read as a table.
    Table,
    /// A directory's entries.
    Directory,
    /// An image.
    Image,
    /// An animated image (GIF or animated WebP).
    Animated,
    /// A multi-page visual document (such as a PDF).
    Paged,
    /// A multi-frame visual contact sheet (such as a video).
    Strip,
    /// A pane the host attached, such as a diff, a tab, or a cover.
    Host,
}

/// A column beside the listing that holds the keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Side {
    /// The view region.
    #[default]
    View,
    /// The region of the persistent tabs, in split mode.
    Tabs,
}

/// A pane a host attached: a tab's, or a provided view's.
#[derive(Clone)]
pub(crate) struct AttachedPane {
    /// The pane's node, which the browser holds beside its own panes.
    pub(crate) node: NodeId,
    /// Footer text for while the pane shows.
    pub(crate) footer: PaneFooter,
    /// How the pane takes the navigation keys.
    pub(crate) keys: PaneKeys,
    /// Whether to reserve a band for the edit label.
    pub(crate) reports_edits: bool,
}

/// A pane a host added as a persistent tab after the view's.
#[derive(Clone)]
struct TabPane {
    /// The pane.
    pane: AttachedPane,
    /// What the tab bar calls it.
    label: String,
    /// The file or directory it stands for, which titles the tabs region
    /// while the tab shows there.
    path: PathBuf,
    /// Optional inline image icon drawn ahead of the tab's label.
    icon: Option<canopy::icon::Icon<'static>>,
}

/// The persistent tabs a host added after the view's tab, and the tab that
/// shows. The tabs stay as the browser moves: only the view's tab follows the
/// selection.
#[derive(Clone, Default)]
pub(crate) struct Tabs {
    /// The panes after the view's tab, in the order the host added them.
    panes: Vec<TabPane>,
    /// The tab that shows: 0 for the view, then one for each pane in `panes`.
    /// In split mode the view always shows, and this is the persistent tab
    /// that the tabs region shows.
    pub(crate) active: usize,
    /// The persistent tab that showed last, from 1, which the tabs region
    /// shows as split mode starts.
    last: usize,
    /// The path that the browser selected when a persistent tab last came
    /// forward. A move of the selection away from it, while the listing has
    /// the keys, brings the view's tab forward again.
    front_selection: Option<PathBuf>,
}

impl Tabs {
    /// Return the pane of the active tab, or nothing on the view's tab.
    pub(crate) fn shown(&self) -> Option<&AttachedPane> {
        self.shown_tab().map(|tab| &tab.pane)
    }

    /// Return the active tab, or nothing on the view's tab.
    fn shown_tab(&self) -> Option<&TabPane> {
        self.active
            .checked_sub(1)
            .and_then(|index| self.panes.get(index))
    }

    /// Return the pane of every tab.
    pub(crate) fn all(&self) -> impl Iterator<Item = &AttachedPane> {
        self.panes.iter().map(|tab| &tab.pane)
    }

    /// Return the index in `panes` of the tab of `pane`.
    fn position(&self, pane: NodeId) -> Option<usize> {
        self.panes.iter().position(|tab| tab.pane.node == pane)
    }

    /// Return why the records break an invariant, or nothing when they hold:
    /// the active tab and the last tab name tabs that exist, the last is a
    /// persistent tab whenever one is open, no pane has two tabs, and in
    /// `split` mode the tabs region shows a persistent tab.
    #[cfg(test)]
    pub(crate) fn check(&self, split: bool) -> std::result::Result<(), String> {
        let count = self.panes.len();
        if self.active > count {
            return Err(format!("active tab {} of {count}", self.active));
        }
        let last_named = if count == 0 {
            self.last == 0
        } else {
            (1..=count).contains(&self.last)
        };
        if !last_named {
            return Err(format!("last tab {} of {count}", self.last));
        }
        if split && count > 0 && self.active == 0 {
            return Err("the tabs region of split mode shows no tab".into());
        }
        for (index, tab) in self.panes.iter().enumerate() {
            if self.panes[..index]
                .iter()
                .any(|other| other.pane.node == tab.pane.node)
            {
                return Err(format!("the pane of tab {} has two tabs", index + 1));
            }
        }
        Ok(())
    }
}

/// Failures that a test injects into the tree effects of the tabs and the
/// cover: the effect at the given count from now fails, once.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Faults {
    /// The tree effects left before the one that fails.
    countdown: std::cell::Cell<Option<usize>>,
}

#[cfg(test)]
impl Faults {
    /// Fail the tree effect after the next `steps` effects.
    fn fail_after(&self, steps: usize) {
        self.countdown.set(Some(steps));
    }

    /// Stop a failure that has not happened, and return whether one waited.
    pub(crate) fn clear(&self) -> bool {
        self.countdown.take().is_some()
    }

    /// Count one tree effect, and fail it if its turn has come.
    fn trip(&self) -> Result<()> {
        match self.countdown.get() {
            Some(0) => {
                self.countdown.set(None);
                Err(canopy::error::Error::Invalid(
                    "injected tree failure".into(),
                ))
            }
            Some(steps) => {
                self.countdown.set(Some(steps - 1));
                Ok(())
            }
            None => Ok(()),
        }
    }
}

/// The records of the tabs, the cover, and the edited marks, kept to roll
/// back an operation whose tree effects failed part way.
struct Placement {
    /// The persistent tabs.
    tabs: Tabs,
    /// The cover.
    cover: Option<Cover>,
    /// The panes marked as holding unsaved changes.
    edited: Vec<NodeId>,
}

/// A host pane that stands in for the view of one file, on the view's tab,
/// while the selection stays on the file.
#[derive(Clone)]
pub(crate) struct Cover {
    /// The pane.
    pub(crate) pane: AttachedPane,
    /// The file it stands for.
    path: PathBuf,
    /// Whether the selection has left the file, so the view shows again and
    /// the pane waits for the host to take it.
    left: bool,
}

impl Cover {
    /// Return why the cover breaks an invariant beside `tabs`, or nothing:
    /// its pane is no persistent tab.
    #[cfg(test)]
    pub(crate) fn check(&self, tabs: &Tabs) -> std::result::Result<(), String> {
        if tabs.position(self.pane.node).is_some() {
            return Err("the cover's pane is also a tab".into());
        }
        Ok(())
    }
}

/// A view that a host provides, such as a diff: its pane, and whether it
/// applies to the selected entry.
pub(crate) struct ProvidedView {
    /// The pane that shows the view.
    pub(crate) pane: AttachedPane,
    /// Whether the view applies, as the host says.
    pub(crate) applies: bool,
    /// Whether the view gives way to an image, as the host says.
    pub(crate) yields_to_images: bool,
    /// What makes the view span the listing, if it does.
    pub(crate) span: Option<span::Span>,
}

/// The host's line below the header.
///
/// Leading runs start at the left edge and trailing runs end at the right
/// edge. When they collide, the trailing runs keep their width and the
/// leading runs are cut.
pub(crate) struct Subheader {
    /// The browser that holds the runs.
    browser: NodeId,
}

impl Subheader {
    /// Construct the line for one browser.
    pub(crate) fn new(browser: NodeId) -> Self {
        Self { browser }
    }
}

impl Widget for Subheader {
    fn layout(&self) -> Layout {
        Layout::row().flex_horizontal(1).fixed_height(1)
    }

    fn render(&mut self, render: &mut Render, context: &dyn ViewContext) -> Result<()> {
        // The runs resolve under the status bar's layer, as the footer's do,
        // so every run keeps the bar's background.
        let area = context.view().view_rect_local();
        let (leading, trailing) = context.with_widget(self.browser, |selector: &FileSelect| {
            Ok((
                selector.subheader_leading.clone(),
                selector.subheader_trailing.clone(),
            ))
        })?;
        let line = area.line(0);
        let trailing_width = trailing.width().min(line.w);
        let gap = u32::from(trailing_width > 0 && !leading.is_empty());
        let room = line.w.saturating_sub(trailing_width.saturating_add(gap));
        render.spans(Line::new(line.tl.x, line.tl.y, room), &leading)?;
        let start = line.tl.x.saturating_add(line.w - trailing_width);
        render.spans(Line::new(start, line.tl.y, trailing_width), &trailing)?;
        Ok(())
    }
}

impl FileSelect {
    /// Show a host label before the header path, or hide it with an empty
    /// label.
    pub fn set_header_badge(&mut self, label: impl Into<String>) {
        self.header_badge = label.into();
    }

    /// Make `pane` the pane of `view`, a view that the host provides, such
    /// as [`View::Diff`]. Return the pane that it replaces, for the host to
    /// reuse or remove.
    ///
    /// `pane` is a detached node, which the browser attaches beside its own
    /// panes. It shows wherever `view` is the view that shows, on the view's
    /// tab. `footer` is the footer text for while it shows, and `keys` says
    /// how it takes the navigation keys. The view applies to nothing until
    /// [`Self::set_view_applies`] says that it does, so a replaced view that
    /// showed gives way to the next view in the order.
    pub fn provide_view(
        &mut self,
        context: &mut dyn Context,
        view: View,
        pane: NodeId,
        footer: PaneFooter,
        keys: impl Into<PaneOptions>,
    ) -> Result<Option<NodeId>> {
        let PaneOptions {
            keys,
            reports_edits,
        } = keys.into();
        let previous = self.take_view(context, view)?;
        context.attach(self.nodes()?.attached, pane)?;
        context.set_layout_override(pane, LayoutOverride::fill())?;
        context.set_hidden(pane, true)?;
        self.provided.insert(
            view,
            ProvidedView {
                pane: AttachedPane {
                    node: pane,
                    footer,
                    keys,
                    reports_edits,
                },
                applies: false,
                yields_to_images: false,
                span: None,
            },
        );
        if previous.is_some() {
            self.sync_views(context)?;
        }
        self.release_keys(context, previous)
    }

    /// Take away the pane of `view`, so that the view applies to nothing,
    /// and return the pane, for the host to reuse or remove. If the pane held
    /// focus, the listing takes the keys.
    pub fn withdraw_view(
        &mut self,
        context: &mut dyn Context,
        view: View,
    ) -> Result<Option<NodeId>> {
        let withdrawn = self.take_view(context, view)?;
        if withdrawn.is_some() {
            self.sync_views(context)?;
        }
        self.release_keys(context, withdrawn)
    }

    /// Detach the pane of `view`, without showing the state again. Return
    /// the pane, and whether it held focus.
    fn take_view(
        &mut self,
        context: &mut dyn Context,
        view: View,
    ) -> Result<Option<(NodeId, bool)>> {
        let Some(node) = self.provided.get(&view).map(|provided| provided.pane.node) else {
            return Ok(None);
        };
        let had_keys = context.is_on_focus_path(node);
        // The record goes only once the pane has left the tree.
        context.detach(node)?;
        self.provided.remove(&view);
        self.edited.retain(|marked| *marked != node);
        Ok(Some((node, had_keys)))
    }

    /// Say whether `view`, a view that the host provides, applies to the
    /// selected entry. It applies only to a file, never to a directory or
    /// to nothing. [`Self::sync_views`] shows the change.
    pub fn set_view_applies(&mut self, view: View, applies: bool) {
        if let Some(provided) = self.provided.get_mut(&view) {
            provided.applies = applies;
        }
    }

    /// Say whether `view`, a view of one file that the host provides, gives
    /// way to the selected image: the image shows where the view order
    /// gives `view`, and `view` shows only when the user picks it. A diff
    /// whose new version is the file itself gives way, since the image shows
    /// that version and the diff of an image holds no text.
    /// [`Self::sync_views`] shows the change.
    pub fn set_view_yields_to_images(&mut self, view: View, yields: bool) {
        if let Some(provided) = self.provided.get_mut(&view) {
            provided.yields_to_images = yields;
        }
    }

    /// Choose the view that shows again, after the host changed which
    /// views apply, and show it if it changed.
    pub fn sync_views(&mut self, context: &mut dyn Context) -> Result<()> {
        if self.chosen_view() != self.view_shown {
            self.show_state(context)?;
        }
        Ok(())
    }

    /// Return the view that shows, or nothing when no view applies.
    #[must_use]
    pub fn shown_view(&self) -> Option<View> {
        self.view_shown
    }

    /// Return the views that apply to the selected entry: the built-in ones
    /// of its subject, and the provided ones, where the subject takes them.
    ///
    /// The host's text row takes them as a file does, so a pick from that
    /// row chooses how the listing's files show. [`Self::view_under`] says
    /// which of them the row itself shows.
    pub(crate) fn applicable_views(&self) -> Vec<View> {
        let mut applicable: Vec<View> = if self.view_subject.takes_provided() {
            self.provided
                .iter()
                .filter(|(_, provided)| provided.applies)
                .map(|(view, _)| *view)
                .collect()
        } else {
            Vec::new()
        };
        applicable.extend_from_slice(views::built_in(self.view_subject));
        applicable
    }

    /// Return whether the persistent tabs show in a column of their own:
    /// split mode, while a tab is open.
    pub(crate) fn split_shown_now(&self) -> bool {
        self.split && !self.tabs.panes.is_empty()
    }

    /// Return the attached pane that shows in the view region: the active
    /// tab's outside split mode, or on the view's tab the cover, or the pane
    /// of the provided view that shows.
    pub(crate) fn shown_attached(&self) -> Option<&AttachedPane> {
        let tab = if self.split_shown_now() {
            None
        } else {
            self.tabs.shown()
        };
        tab.or_else(|| self.shown_cover()).or_else(|| {
            self.view_shown
                .and_then(|view| self.provided.get(&view))
                .map(|provided| &provided.pane)
        })
    }

    /// Return every attached pane: the tabs, the cover, and the panes of
    /// the provided views.
    pub(crate) fn attached_panes(&self) -> impl Iterator<Item = &AttachedPane> {
        self.tabs
            .all()
            .chain(self.cover.iter().map(|cover| &cover.pane))
            .chain(self.provided.values().map(|provided| &provided.pane))
    }

    /// Return whether the browser holds `pane` as an attached pane.
    fn holds(&self, pane: NodeId) -> bool {
        self.attached_panes().any(|attached| attached.node == pane)
    }

    /// Return the attached panes of the view region: the cover, the provided
    /// views', and outside split mode the tabs'.
    pub(crate) fn view_panes(&self) -> impl Iterator<Item = &AttachedPane> {
        let tabs = (!self.split_shown_now()).then(|| self.tabs.all());
        tabs.into_iter()
            .flatten()
            .chain(self.cover.iter().map(|cover| &cover.pane))
            .chain(self.provided.values().map(|provided| &provided.pane))
    }

    /// Return the cover while it shows on the view's tab: until the
    /// selection leaves its file.
    pub(crate) fn shown_cover(&self) -> Option<&AttachedPane> {
        self.cover
            .as_ref()
            .filter(|cover| !cover.left)
            .map(|cover| &cover.pane)
    }

    /// Show `pane` on the view's tab in place of the view of `path`, the
    /// selected file, while the selection stays on it, as an editor of the
    /// file does. `pane` is a detached node, which the browser attaches
    /// beside its own panes. `footer` and `keys` work as they do for
    /// [`Self::provide_view`]. A cover that the browser held is detached,
    /// and loses its edited mark, as [`Self::uncover_view`] does; the host
    /// still owns its node.
    ///
    /// When the selection leaves `path`, the view shows again, and the
    /// browser wakes the host, which takes the pane with
    /// [`Self::left_cover`] and [`Self::uncover_view`].
    ///
    /// On an error the browser rolls back: the cover it held stays, and
    /// `pane` is detached again. Focus is not restored, so the keys may
    /// move to the listing.
    pub fn cover_view(
        &mut self,
        context: &mut dyn Context,
        pane: NodeId,
        path: PathBuf,
        footer: PaneFooter,
        keys: impl Into<PaneOptions>,
    ) -> Result<()> {
        let PaneOptions {
            keys,
            reports_edits,
        } = keys.into();
        let saved = self.placement();
        let cover = Cover {
            pane: AttachedPane {
                node: pane,
                footer,
                keys,
                reports_edits,
            },
            path,
            left: false,
        };
        self.attach_cover(context, cover)
            .map_err(|error| self.roll_back(context, saved, &[pane], error))
    }

    /// Attach the pane of `cover`, detach the cover it replaces, and record
    /// it, in that order.
    fn attach_cover(&mut self, context: &mut dyn Context, cover: Cover) -> Result<()> {
        let pane = cover.pane.node;
        self.refuse_held(pane)?;
        self.place_pane(context, self.nodes()?.attached, pane)?;
        let replaced = self.cover.as_ref().map(|old| old.pane.node);
        let left = replaced.map(|old| (old, context.is_on_focus_path(old)));
        if let Some(old) = replaced {
            self.tree_step()?;
            context.detach(old)?;
            self.edited.retain(|marked| *marked != old);
        }
        self.cover = Some(cover);
        self.tree_step()?;
        self.show_state(context)?;
        self.release_keys(context, left).map(drop)
    }

    /// Take the cover away from the view's tab, and return its pane, for
    /// the host to keep as a tab or remove. The pane loses its edited mark:
    /// a host that keeps it as a tab marks it again. If the pane held focus,
    /// the listing takes the keys.
    ///
    /// On an error the browser rolls back, and the cover stays. Focus is
    /// not restored, so the keys may move to the listing.
    pub fn uncover_view(&mut self, context: &mut dyn Context) -> Result<Option<NodeId>> {
        let Some(node) = self.cover.as_ref().map(|cover| cover.pane.node) else {
            return Ok(None);
        };
        let had_keys = context.is_on_focus_path(node);
        let saved = self.placement();
        self.detach_cover(context, node, had_keys)
            .map_err(|error| self.roll_back(context, saved, &[], error))
    }

    /// Detach the cover's pane, `node`, then drop its record and its mark.
    fn detach_cover(
        &mut self,
        context: &mut dyn Context,
        node: NodeId,
        had_keys: bool,
    ) -> Result<Option<NodeId>> {
        self.tree_step()?;
        context.detach(node)?;
        self.cover = None;
        self.edited.retain(|marked| *marked != node);
        self.tree_step()?;
        self.show_state(context)?;
        self.release_keys(context, Some((node, had_keys)))
    }

    /// Return the pane of the cover whose file the selection has left, for
    /// the host to take with [`Self::uncover_view`].
    #[must_use]
    pub fn left_cover(&self) -> Option<NodeId> {
        self.cover
            .as_ref()
            .filter(|cover| cover.left)
            .map(|cover| cover.pane.node)
    }

    /// Return the pane of the cover and the file it stands for, while one
    /// covers the view's tab or waits for the host.
    #[must_use]
    pub fn cover(&self) -> Option<(NodeId, &Path)> {
        self.cover
            .as_ref()
            .map(|cover| (cover.pane.node, cover.path.as_path()))
    }

    /// Note that the selection has left the cover's file, and wake the host
    /// to take the pane.
    pub(crate) fn follow_cover(&mut self) {
        let selected = self.selected_path();
        let Some(cover) = self.cover.as_mut().filter(|cover| !cover.left) else {
            return;
        };
        if selected.as_deref() != Some(cover.path.as_path()) {
            cover.left = true;
            self.wake_host();
        }
    }

    /// Return the pane that the tabs region shows, in split mode.
    pub(crate) fn tabs_pane(&self) -> Option<&AttachedPane> {
        self.tabs.shown().filter(|_| self.split_shown_now())
    }

    /// Return whether a tab other than the view's shows in the view region.
    pub(crate) fn tab_shows(&self) -> bool {
        !self.split_shown_now() && self.tabs.shown().is_some()
    }

    /// Return the frame that holds the persistent tabs' panes: the tabs
    /// region's in split mode, and the view region's otherwise.
    fn tab_frame(&self) -> Result<NodeId> {
        let nodes = self.nodes()?;
        Ok(if self.split {
            nodes.tabs_attached
        } else {
            nodes.attached
        })
    }

    /// Return the column beside the listing that has the keys, if one does.
    pub(crate) fn side_with_keys(&self, context: &dyn ViewContext) -> Option<Side> {
        if self.view_has_keys(context) {
            Some(Side::View)
        } else if self.tabs_have_keys(context) {
            Some(Side::Tabs)
        } else {
            None
        }
    }

    /// Add `pane` as a persistent tab after the others, and show it.
    ///
    /// The view region shows a tab bar while a persistent tab is open: the
    /// view's tab first, then one for each pane in the order the host added
    /// them. A persistent tab stays as the browser moves, until the host
    /// removes it. `pane` is a detached node, which the browser attaches
    /// beside its own panes. `label` names its tab, and `path`, the file or
    /// directory it stands for, titles the tabs region of split mode while
    /// the tab shows there. `footer` and `keys` work as they do for
    /// [`Self::provide_view`]. If the view had the keys, the new tab takes
    /// them.
    ///
    /// The browser records the tab only once `pane` is attached. On an
    /// error it rolls back: `pane` is no tab and is detached again, and the
    /// other tabs, the active tab, and the cover stay as they were. Focus
    /// is not restored, so the keys may move to the listing. The host still
    /// owns the node.
    pub fn add_tab(
        &mut self,
        context: &mut dyn Context,
        pane: NodeId,
        label: impl Into<String>,
        path: PathBuf,
        footer: PaneFooter,
        keys: impl Into<PaneOptions>,
    ) -> Result<()> {
        let PaneOptions {
            keys,
            reports_edits,
        } = keys.into();
        let side = self.side_with_keys(context);
        let saved = self.placement();
        let tab = TabPane {
            pane: AttachedPane {
                node: pane,
                footer,
                keys,
                reports_edits,
            },
            label: label.into(),
            path,
            icon: None,
        };
        self.attach_tab(context, tab, side)
            .map_err(|error| self.roll_back(context, saved, &[pane], error))
    }

    /// Attach the pane of `tab`, then record it and show it.
    fn attach_tab(
        &mut self,
        context: &mut dyn Context,
        tab: TabPane,
        side: Option<Side>,
    ) -> Result<()> {
        self.refuse_held(tab.pane.node)?;
        self.place_pane(context, self.tab_frame()?, tab.pane.node)?;
        self.tabs.panes.push(tab);
        self.bring_forward(self.tabs.panes.len());
        self.tree_step()?;
        self.show_tab(context, side, true)
    }

    /// Show the tab of `pane`, if it is a tab, and return whether it is. The
    /// tab takes the keys.
    pub fn show_tab_of(&mut self, context: &mut dyn Context, pane: NodeId) -> Result<bool> {
        let Some(index) = self.tabs.position(pane) else {
            return Ok(false);
        };
        // The view's tab comes first, so the pane's tab is number index + 1.
        self.activate_tab(context, index + 1)?;
        // An open modal keeps the keys until it closes.
        context.focus_when_admitted(pane)?;
        Ok(true)
    }

    /// Return what the view shows.
    #[must_use]
    pub fn view_content(&self) -> ViewContent {
        match self.view_pane {
            ViewPane::Text => ViewContent::Text,
            ViewPane::Markdown if self.view_preview_label.is_some() => ViewContent::PreviewMarkdown,
            ViewPane::Markdown => ViewContent::Markdown,
            ViewPane::Table => ViewContent::Table,
            ViewPane::Listing => ViewContent::Directory,
            ViewPane::Image => ViewContent::Image,
            ViewPane::Animated => ViewContent::Animated,
            ViewPane::Paged => ViewContent::Paged,
            ViewPane::Strip => ViewContent::Strip,
            ViewPane::Attached => ViewContent::Host,
        }
    }

    /// Return the rendered Markdown currently shown by a preview handler (such
    /// as EPUB or DOCX), so a pinned tab can display immediately.
    #[must_use]
    pub fn view_preview_markdown(&self) -> Option<String> {
        (self.view_pane == ViewPane::Markdown && self.view_preview_label.is_some())
            .then(|| self.images.shown_markdown())
            .flatten()
    }

    /// Return the zero-based page currently shown by a paged visual view (such
    /// as a PDF), for hosts that pin the view at the same page.
    pub fn view_paged_index(&self, context: &dyn ViewContext) -> Result<Option<usize>> {
        if self.view_pane != ViewPane::Paged {
            return Ok(None);
        }
        context.with_widget(
            self.nodes()?.paged,
            |pane: &crate::paged_pane::PagedImagePane| Ok(Some(pane.page())),
        )
    }

    /// Return a clone of the currently loaded animation while an animated image
    /// preview shows, so a pinned tab can display immediately.
    pub fn view_animated_snapshot(
        &self,
        context: &dyn ViewContext,
    ) -> Result<Option<crate::preview::AnimatedImage>> {
        if self.view_pane != ViewPane::Animated {
            return Ok(None);
        }
        context.with_widget(
            self.nodes()?.animated,
            |pane: &crate::animated_pane::AnimatedImagePane| Ok(pane.snapshot()),
        )
    }

    /// Pause any live video playback in the view pane (for example before
    /// opening microphone dictation).
    pub fn pause_active_media(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Ok(nodes) = self.nodes() {
            context.with_widget_mut(
                nodes.strip,
                |pane: &mut crate::strip_pane::FilmstripPane, ctx| pane.pause_playback(ctx),
            )?;
        }
        Ok(())
    }

    /// Return a clone of the currently loaded contact-sheet frames while a
    /// strip preview shows, so a pinned tab can display immediately.
    pub fn view_strip_snapshot(
        &self,
        context: &dyn ViewContext,
    ) -> Result<Option<crate::preview::StripFrames>> {
        if self.view_pane != ViewPane::Strip {
            return Ok(None);
        }
        context.with_widget(
            self.nodes()?.strip,
            |pane: &crate::strip_pane::FilmstripPane| Ok(pane.snapshot()),
        )
    }

    /// Return where the view's reader reads while it shows rendered
    /// Markdown, so a host can show the same file at the same place.
    pub fn view_position(
        &self,
        context: &dyn ViewContext,
    ) -> Result<Option<canopy_markdown::ReaderPosition>> {
        if self.view_pane != ViewPane::Markdown {
            return Ok(None);
        }
        context.with_widget(
            self.nodes()?.markdown,
            |reader: &canopy_markdown::Markdown| Ok(Some(reader.position(context)?)),
        )
    }

    /// Return the pane and the label of each persistent tab, in tab order.
    #[must_use]
    pub fn tab_panes(&self) -> Vec<(NodeId, String)> {
        self.tabs
            .panes
            .iter()
            .map(|tab| (tab.pane.node, tab.label.clone()))
            .collect()
    }

    /// Set or clear an inline image icon shown on the persistent tab of `pane`.
    pub fn set_tab_icon(
        &mut self,
        context: &mut dyn Context,
        pane: NodeId,
        icon: Option<canopy::icon::Icon<'static>>,
    ) -> Result<()> {
        let Some(index) = self.tabs.position(pane) else {
            return Ok(());
        };
        if self.tabs.panes[index].icon == icon {
            return Ok(());
        }
        self.tabs.panes[index].icon = icon;
        self.sync_tab_bar(context)?;
        self.sync_column_bar(context)
    }

    /// Return the pane of the persistent tab that shows, or nothing while
    /// the view's tab shows.
    #[must_use]
    pub fn shown_tab(&self) -> Option<NodeId> {
        self.tabs.shown().map(|pane| pane.node)
    }

    /// Remove the tab of `pane`, and return whether there was one.
    ///
    /// If the tab was active, the tab before it shows. If the pane held
    /// focus, the listing takes the keys. The pane loses its edited mark.
    ///
    /// The browser drops the tab's record only once `pane` is detached. On
    /// an error it rolls back: the tab stays, attached and usable, with its
    /// mark, and the active tab stays as it was. Focus is not restored, so
    /// the keys may move to the listing. The host still owns the node, and
    /// removes it from the tree only after a success.
    pub fn remove_tab(&mut self, context: &mut dyn Context, pane: NodeId) -> Result<bool> {
        let Some(index) = self.tabs.position(pane) else {
            return Ok(false);
        };
        let had_keys = context.is_on_focus_path(pane);
        let saved = self.placement();
        self.detach_tab(context, index, had_keys)
            .map(|()| true)
            .map_err(|error| self.roll_back(context, saved, &[], error))
    }

    /// Detach the pane of the tab at `index` in `panes`, then drop its
    /// record, and show what remains.
    fn detach_tab(
        &mut self,
        context: &mut dyn Context,
        index: usize,
        had_keys: bool,
    ) -> Result<()> {
        let pane = self.tabs.panes[index].pane.node;
        self.tree_step()?;
        context.detach(pane)?;
        self.tabs.panes.remove(index);
        self.edited.retain(|marked| *marked != pane);
        // The view's tab comes first, so the pane's tab was number index + 1.
        // An active tab at or after it moves back one, and so does the last
        // tab after it. The last tab, when it goes, gives way to the one
        // before it, or to the first.
        let removed = index + 1;
        if self.tabs.active >= removed {
            self.tabs.active -= 1;
        }
        if self.tabs.last > removed {
            self.tabs.last -= 1;
        } else if self.tabs.last == removed {
            self.tabs.last = index.max(1);
        }
        self.tabs.last = self.tabs.last.min(self.tabs.panes.len());
        self.tree_step()?;
        // The tabs region always shows a tab, and goes with the last.
        if self.split && !self.tabs.panes.is_empty() && self.tabs.active == 0 {
            self.tabs.active = 1;
        }
        self.sync_panes(context)?;
        self.release_keys(context, Some((pane, had_keys))).map(drop)
    }

    /// Refuse `pane` when the browser already holds it as an attached pane,
    /// which has one place at a time.
    fn refuse_held(&self, pane: NodeId) -> Result<()> {
        if self.holds(pane) {
            return Err(canopy::error::Error::Invalid(format!(
                "the browser already holds the pane {pane:?}"
            )));
        }
        Ok(())
    }

    /// Count one tree effect of the tabs or the cover, where a test can
    /// inject a failure.
    #[cfg_attr(
        not(test),
        expect(
            clippy::unused_self,
            clippy::unnecessary_wraps,
            reason = "a test injects a failure here"
        )
    )]
    fn tree_step(&self) -> Result<()> {
        #[cfg(test)]
        self.faults.trip()?;
        Ok(())
    }

    /// Attach `pane` to `frame` to fill it, unless it is there already. A
    /// pane attached elsewhere fails, because Canopy attaches only a
    /// detached node.
    fn place_pane(&self, context: &mut dyn Context, frame: NodeId, pane: NodeId) -> Result<()> {
        if context.parent_of(pane) != Some(frame) {
            self.tree_step()?;
            context.attach(frame, pane)?;
        }
        self.tree_step()?;
        context.set_layout_override(pane, LayoutOverride::fill())
    }

    /// Return the records of the tabs, the cover, and the edited marks.
    fn placement(&self) -> Placement {
        Placement {
            tabs: self.tabs.clone(),
            cover: self.cover.clone(),
            edited: self.edited.clone(),
        }
    }

    /// Restore `saved`, the records from before an operation that failed
    /// with `error`, and make the tree follow them as far as it can: each
    /// recorded pane is attached where it belongs, and each of `strays` that
    /// the records do not hold is detached. Return `error`.
    ///
    /// Focus is not restored: a pane that held it and left the tree before
    /// the failure comes back without it, and the keys may stay with the
    /// listing.
    fn roll_back(
        &mut self,
        context: &mut dyn Context,
        saved: Placement,
        strays: &[NodeId],
        error: canopy::error::Error,
    ) -> canopy::error::Error {
        self.tabs = saved.tabs;
        self.cover = saved.cover;
        self.edited = saved.edited;
        // A stray that the browser holds elsewhere, such as a provided
        // view's pane, stays where it is.
        for stray in strays {
            if !self.holds(*stray) && context.parent_of(*stray).is_some() {
                let _ = context.detach(*stray);
            }
        }
        let tabs: Vec<NodeId> = self.tabs.all().map(|pane| pane.node).collect();
        if let Ok(frame) = self.tab_frame() {
            for pane in tabs {
                let _ = self.place_pane(context, frame, pane);
            }
        }
        if let (Some(cover), Ok(nodes)) = (
            self.cover.as_ref().map(|cover| cover.pane.node),
            self.nodes(),
        ) {
            let _ = self.place_pane(context, nodes.attached, cover);
        }
        let _ = self.sync_side_columns(context);
        let _ = self.sync_panes(context);
        error
    }

    /// Return why the attached panes break an invariant, or nothing: the
    /// tabs and the cover hold, no pane has two places, each pane is
    /// attached where its place says, a mark names an attached pane, and a
    /// view that shows and is not built in is provided, so a withdrawn view
    /// never shows.
    #[cfg(test)]
    fn check_attached(&self, context: &dyn ViewContext) -> std::result::Result<(), String> {
        self.tabs.check(self.split)?;
        if let Some(cover) = &self.cover {
            cover.check(&self.tabs)?;
        }
        let nodes = self.nodes().map_err(|error| error.to_string())?;
        let frame = if self.split {
            nodes.tabs_attached
        } else {
            nodes.attached
        };
        let placed = self
            .tabs
            .all()
            .map(|pane| (pane.node, frame, "tab"))
            .chain(
                self.cover
                    .iter()
                    .map(|cover| (cover.pane.node, nodes.attached, "cover")),
            )
            .chain(
                self.provided
                    .values()
                    .map(|provided| (provided.pane.node, nodes.attached, "provided view")),
            )
            .collect::<Vec<_>>();
        for (index, (pane, parent, place)) in placed.iter().enumerate() {
            if placed[..index].iter().any(|(other, _, _)| other == pane) {
                return Err(format!("the pane of a {place} has two places"));
            }
            if context.parent_of(*pane) != Some(*parent) {
                return Err(format!(
                    "the pane of a {place} is not attached in its frame"
                ));
            }
        }
        if let Some(marked) = self
            .edited
            .iter()
            .find(|marked| !placed.iter().any(|(pane, _, _)| pane == *marked))
        {
            return Err(format!("the mark of {marked:?} names no attached pane"));
        }
        if let Some(view) = self.view_shown
            && !views::built_in(self.view_subject).contains(&view)
            && !self.provided.contains_key(&view)
        {
            return Err(format!("the view {view:?} shows, but nothing provides it"));
        }
        Ok(())
    }

    /// Show the current state with the active tab, and give the keys back
    /// to the side that had them, `side`: outside split mode the view's keys
    /// go to the tab that shows there, and in split mode the tabs region's
    /// keys go to its tab. A `new` tab of split mode takes the view's keys
    /// too.
    fn show_tab(&mut self, context: &mut dyn Context, side: Option<Side>, new: bool) -> Result<()> {
        self.show_state(context)?;
        match (self.split_shown_now(), side) {
            (false, Some(_)) => self.give_view_keys(context),
            (true, Some(Side::Tabs)) => self.give_tabs_keys(context),
            (true, Some(Side::View)) if new => self.give_tabs_keys(context),
            _ => Ok(()),
        }
    }

    /// Give the listing the keys if a pane that left held focus, and return
    /// the pane.
    fn release_keys(
        &mut self,
        context: &mut dyn Context,
        left: Option<(NodeId, bool)>,
    ) -> Result<Option<NodeId>> {
        if left.is_some_and(|(_, had_keys)| had_keys) {
            self.give_listing_keys(context)?;
        }
        Ok(left.map(|(node, _)| node))
    }

    /// Return the attached pane that shows in the view region: the pane of
    /// the persistent tab that shows there, or on the view's tab its cover
    /// or the pane of the provided view that shows.
    #[must_use]
    pub fn current_pane(&self) -> Option<NodeId> {
        self.shown_attached().map(|pane| pane.node)
    }

    /// Replace the host's items in the footer line.
    ///
    /// A host owns this content, so the browser never reads the filesystem for
    /// it. Each item gathers at its own end of the line, keeps its place by its
    /// priority, and may give a compact form for a short line. Each run draws
    /// with its own style rule, resolved against the host theme. The view
    /// alone hides the host's items.
    pub fn set_footer_items(&mut self, items: Vec<StatusItem>) {
        self.footer = items;
    }

    /// Replace the host's line below the header, or hide it with no runs.
    ///
    /// `leading` runs start at the left edge and `trailing` runs end at the
    /// right edge. When they collide, the trailing runs keep their width.
    /// Each run draws with its own style rule, resolved against the host
    /// theme. The line also shows over the view alone.
    pub fn set_subheader(
        &mut self,
        context: &mut dyn Context,
        leading: impl Into<SpanLine<'static>>,
        trailing: impl Into<SpanLine<'static>>,
    ) -> Result<()> {
        self.subheader_leading = leading.into();
        self.subheader_trailing = trailing.into();
        self.sync_subheader(context)
    }

    /// Show the line below the header exactly while it holds runs.
    pub(crate) fn sync_subheader(&self, context: &mut dyn Context) -> Result<()> {
        let Some(nodes) = self.nodes else {
            return Ok(());
        };
        let hidden = self.subheader_leading.is_empty() && self.subheader_trailing.is_empty();
        context.set_hidden(nodes.subheader, hidden).map(drop)
    }

    /// Return the text of the line below the header, leading then trailing,
    /// for tests.
    #[cfg(test)]
    pub(crate) fn subheader_text(&self) -> (String, String) {
        (
            self.subheader_leading.text(),
            self.subheader_trailing.text(),
        )
    }

    /// Wake `wake` whenever the browser syncs a change to its panes.
    ///
    /// The browser never polls its host, so a host that follows the listing
    /// registers a wake here and reads the browser's state when it arrives.
    /// Pass `None` to stop receiving wakes.
    /// @param wake The host's wake handle, or none to stop.
    pub fn set_host_wake(&mut self, wake: Option<NodeWakeHandle>) {
        self.host_wake = wake;
    }

    /// Keep the parent key from going above `floor`, such as the root of a
    /// vault the host reads, or let it go anywhere again with none. Other
    /// moves, such as a jump to a bookmark, are the host's to bound.
    ///
    /// A link the browser crossed from outside the floor no longer leads
    /// back while the floor holds, so the parent column can move.
    pub fn set_floor(&mut self, context: &mut dyn Context, floor: Option<PathBuf>) -> Result<()> {
        self.require_browser()?;
        let before = self.parent_place();
        self.floor = floor.map(|floor| fs::canonicalize(&floor).unwrap_or(floor));
        let after = self.parent_place();
        if before == after {
            return Ok(());
        }
        self.reload_parent();
        self.directory_watch
            .track_parent(after.as_ref().map(|place| place.directory.as_path()));
        if self.nodes.is_some() {
            self.show_parent(context)?;
        }
        Ok(())
    }

    /// Find each Markdown note's notes root with `roots`, the directory its
    /// links resolve within, such as an Obsidian vault. Without one, a
    /// note's links resolve as paths from its own directory, and what it
    /// embeds stays within that directory. A link that names nothing shows
    /// faint only within a root that searches.
    ///
    /// The browser drops the index and the watchers of the roots it had.
    pub fn set_notes_roots(&mut self, roots: Option<crate::NotesRoots>) {
        self.notes_roots = roots;
        self.forget_link_roots();
        // A note already shown resolves its links again.
        if let Some((_, path)) = &self.markdown_document {
            self.links.notes = self.notes_roots.as_ref().and_then(|roots| roots(path));
            self.links.recheck = true;
        }
    }

    /// Learn of changes from the host's watch service, rather than check
    /// what the browser shows on a timer. Pass `None` to check on a timer
    /// again.
    pub fn set_watch_feed(&mut self, feed: Option<Box<dyn crate::WatchFeed>>) {
        self.watch_feed = feed;
        self.links.roots.clear();
        // The image directories watch through the new service, or none.
        for (_, _, slot) in &mut self.links.images.directories {
            *slot = None;
        }
        self.reset_link_indexes();
        self.directory_watch.clear_feeds();
        if let Some(watch) = &mut self.view_watch {
            watch.feeds = [None, None];
        }
        if let Some(flat) = &mut self.flat {
            flat.feed = None;
        }
    }

    /// Wake the host, when one registered.
    pub(crate) fn wake_host(&self) {
        if let Some(wake) = &self.host_wake {
            let _ = wake.wake();
        }
    }

    /// Return the status the footer carries after the host runs. The search
    /// bar carries the query and its match count, so the footer leaves them
    /// out.
    pub(crate) fn status_text(&self, pane: Option<(&PaneFooter, bool)>) -> String {
        if !self.search.is_open()
            && let Some((footer, true)) = pane
        {
            return footer.focused.clone();
        }
        if let Some(find) = &self.find {
            return find.footer();
        }
        if self.view_only() {
            return String::new();
        }
        if self.flat() {
            return format!(" {}", self.flat_status());
        }
        if self.directory.truncated {
            return format!(" {DIRECTORY_ENTRY_LIMIT}+ entries");
        }
        pane.map_or_else(String::new, |(footer, _)| footer.unfocused.clone())
    }

    /// Return the labels of the tabs, the view's first, or none while no
    /// persistent tab is open.
    pub(crate) fn current_tab_labels(&self) -> Vec<String> {
        if self.tabs.panes.is_empty() {
            return Vec::new();
        }
        iter::once(VIEW_TAB.to_owned())
            .chain(self.tabs.panes.iter().map(|tab| tab.label.clone()))
            .collect()
    }

    /// Use [`PaneKeys::with_edit_tracking`] when attaching an editor to keep
    /// its height stable across the first edit and subsequent saves.
    /// Mark `pane`, an attached pane such as a tab or a cover, as holding
    /// unsaved changes, or clear the mark. Its tab's label ends with `●`,
    /// and while it shows, the frame of its column carries `● edited` at
    /// its top right. The mark stays with the pane until the host clears it,
    /// or the pane leaves: a tab removed, a cover taken away, or a provided
    /// view withdrawn. A pane that is not attached takes no mark.
    pub fn set_pane_edited(
        &mut self,
        context: &mut dyn Context,
        pane: NodeId,
        edited: bool,
    ) -> Result<()> {
        if self.pane_edited(pane) == edited {
            return Ok(());
        }
        // Only an attached pane carries a mark.
        if edited && !self.holds(pane) {
            return Ok(());
        }
        if edited {
            self.edited.push(pane);
        } else {
            self.edited.retain(|marked| *marked != pane);
        }
        self.sync_tab_bar(context)?;
        self.sync_column_bar(context)
    }

    /// Return whether `pane` holds unsaved changes, as its host says.
    #[must_use]
    pub fn pane_edited(&self, pane: NodeId) -> bool {
        self.edited.contains(&pane)
    }

    /// Return `label`, the label of the tab of `pane`, with the mark of
    /// unsaved changes when the pane holds them.
    fn marked_label(&self, pane: Option<NodeId>, label: &str) -> String {
        if pane.is_some_and(|pane| self.pane_edited(pane)) {
            format!("{label} {EDITED_MARK}")
        } else {
            label.to_owned()
        }
    }

    /// Return the labels that the view region's tab bar shows: those of
    /// [`Self::current_tab_labels`], marked. The view's tab carries the mark
    /// of its cover.
    /// Return the labels and optional icons that the tab bar shows above the
    /// view, or empty while no persistent tab is open.
    pub(crate) fn bar_tabs(&self) -> Vec<(String, Option<canopy::icon::Icon<'static>>)> {
        if self.tabs.panes.is_empty() {
            return Vec::new();
        }
        let cover = self.cover.as_ref().map(|cover| cover.pane.node);
        iter::once((self.marked_label(cover, VIEW_TAB), None))
            .chain(self.tabs.panes.iter().map(|tab| {
                (
                    self.marked_label(Some(tab.pane.node), &tab.label),
                    tab.icon.clone(),
                )
            }))
            .collect()
    }

    /// Return the labels and optional icons that the tab bar of split mode
    /// shows: those of the persistent tabs, marked.
    pub(crate) fn column_bar_tabs(&self) -> Vec<(String, Option<canopy::icon::Icon<'static>>)> {
        self.tabs
            .panes
            .iter()
            .map(|tab| {
                (
                    self.marked_label(Some(tab.pane.node), &tab.label),
                    tab.icon.clone(),
                )
            })
            .collect()
    }

    /// Label the frames of the view region and of the tabs region with
    /// `● edited` while the pane that shows there holds unsaved changes, and
    /// title the tabs region with the path of its tab. The path gives way at
    /// its start, so the name stays.
    pub(crate) fn sync_frame_labels(&self, context: &mut dyn Context) -> Result<()> {
        let nodes = self.nodes()?;
        let in_view = self
            .shown_attached()
            .filter(|_| self.view_pane == ViewPane::Attached);
        let in_tabs = self.tabs_pane();
        let labels =
            [(nodes.region, in_view), (nodes.tabs_region, in_tabs)].map(|(region, pane)| {
                let edited = pane.is_some_and(|pane| self.pane_edited(pane.node));
                (region, if edited { EDITED_LABEL } else { "" })
            });
        let title = self
            .tabs
            .shown_tab()
            .filter(|_| self.split_shown_now())
            .map_or_else(String::new, |tab| display_path(&tab.path));
        let reserve = !title.is_empty()
            || [in_view, in_tabs]
                .into_iter()
                .flatten()
                .any(|pane| pane.reports_edits || self.pane_edited(pane.node));
        context.update(nodes.columns, |columns: &mut Columns| {
            columns.set_header_reserved(reserve);
            for (region, label) in labels {
                columns.set_label_with_fallback(region, EDITED_STYLE, label, EDITED_MARK);
            }
            columns.set_title(nodes.tabs_region, TITLE_STYLE, title, Truncate::Start);
        })
    }

    /// Make the tab at `index` the active one, and note what the browser
    /// selects as a persistent tab comes forward.
    fn bring_forward(&mut self, index: usize) {
        self.tabs.active = index;
        if index > 0 {
            self.tabs.last = index;
            self.tabs.front_selection = self.selected_path();
        }
    }

    /// Show the tab at `index`, clamped to the last. In split mode the view
    /// always shows, so the view's tab number shows nothing new.
    pub(crate) fn activate_tab(&mut self, context: &mut dyn Context, index: usize) -> Result<()> {
        let side = self.side_with_keys(context);
        let index = index.min(self.tabs.panes.len());
        if index == self.tabs.active || (index == 0 && self.split_shown_now()) {
            return Ok(());
        }
        self.bring_forward(index);
        self.show_tab(context, side, false)
    }

    /// Show the tab `delta` places from the active one, wrapping around: in
    /// split mode among the persistent tabs alone, and otherwise from the
    /// view's tab. Without a persistent tab, a warning says so.
    pub(crate) fn step_tab(&mut self, context: &mut dyn Context, delta: i32) -> Result<()> {
        if self.tabs.panes.is_empty() {
            return context.notify(NoticePost::warning("no tabs"));
        }
        // In split mode the tabs count from 0 here, and the view's has none.
        let (count, current, first) = if self.split_shown_now() {
            (self.tabs.panes.len(), self.tabs.active.saturating_sub(1), 1)
        } else {
            (self.tabs.panes.len() + 1, self.tabs.active, 0)
        };
        let step = usize::try_from(delta.unsigned_abs()).map_or(0, |step| step % count);
        let next = if delta < 0 {
            current + count - step
        } else {
            current + step
        };
        self.activate_tab(context, next % count + first)
    }

    /// Show the persistent tabs in a column of their own, right of the view,
    /// or in the view region again, as the split option says.
    ///
    /// The tabs region shows the tab that showed last. A tab that had the
    /// keys keeps them as it moves. Back in the view region, a tab stays in
    /// front only when the tabs region had the keys.
    pub(crate) fn show_split(&mut self, context: &mut dyn Context, on: bool) -> Result<()> {
        if self.split == on {
            return Ok(());
        }
        let side = self.side_with_keys(context);
        let panes: Vec<NodeId> = self.tabs.all().map(|pane| pane.node).collect();
        let focused = panes.iter().any(|pane| context.is_on_focus_path(*pane));
        self.split = on;
        let frame = self.tab_frame()?;
        for pane in panes {
            context.detach(pane)?;
            context.attach(frame, pane)?;
            context.set_layout_override(pane, LayoutOverride::fill())?;
        }
        let count = self.tabs.panes.len();
        if on && count > 0 && self.tabs.active == 0 {
            self.tabs.active = self.tabs.last.clamp(1, count);
        } else if !on && side != Some(Side::Tabs) {
            self.tabs.active = 0;
        }
        self.show_state(context)?;
        match (on, focused, side) {
            (true, true, _) if self.split_shown_now() => self.give_tabs_keys(context),
            (_, _, Some(_)) | (false, true, _) => self.give_view_keys(context),
            _ => Ok(()),
        }
    }

    /// Bring the view's tab forward when the user has moved the listing's
    /// selection while a persistent tab shows. A selection that moves while
    /// the tab has the keys, as when a terminal removes a file, leaves the
    /// tab in front, and becomes the selection that later moves start from.
    pub(crate) fn follow_selection(&mut self, context: &dyn ViewContext) {
        // In split mode the view shows beside the tabs, and follows alone.
        if !self.tab_shows() {
            return;
        }
        let selected = self.selected_path();
        if self.view_has_keys(context) {
            self.tabs.front_selection = selected;
        } else if selected != self.tabs.front_selection {
            self.tabs.active = 0;
        }
    }
}

impl FileSelect {
    /// Return the options of a reader that the browser serves: that it
    /// follows links at once, its executor, and whether it centers its
    /// content, as centered mode says. The view's reader takes them, and so
    /// does a reader that a host mounts and has the browser serve with
    /// [`Self::serve_reader`].
    #[must_use]
    pub fn reader_options(&self) -> canopy_markdown::MarkdownOptions {
        canopy_markdown::MarkdownOptions {
            follow_links: true,
            source_wrap: self.source_wrap,
            line_numbers: self.line_numbers,
            centered: self.centered,
            executor: self.markdown_executor.clone(),
            ..Default::default()
        }
    }

    /// Return where the view's reader reads, and a byte of the block that its
    /// cursor marks, so a host can open the same file at the same place, as
    /// an editor of the file does. The position names the source byte at a
    /// row of the view, and the row. There is none unless the view has the
    /// keys and shows a Markdown document rendered, with no inspector open
    /// and the block cursor on a block.
    pub fn marked_block(
        &self,
        context: &dyn ViewContext,
    ) -> Result<Option<(canopy_markdown::ReaderPosition, usize)>> {
        if self.view_pane != ViewPane::Markdown
            || self.markdown_document.is_none()
            || !self.view_has_keys(context)
        {
            return Ok(None);
        }
        context.with_widget(self.nodes()?.markdown, |reader: &Markdown| {
            if reader.view_type() != canopy_markdown::ViewType::Rendered || reader.inspector_open()
            {
                return Ok(None);
            }
            let Some(unit) = reader.selected_block() else {
                return Ok(None);
            };
            Ok(Some((reader.position(context)?, unit.range.start)))
        })
    }

    /// Return why a follow can no longer move the browser, or nothing. The
    /// reader that followed it must still be served, hold the text that the
    /// link was followed in, so an edit since refuses it, and, for the
    /// view's reader, own the view: it shows, on the view's tab, the file
    /// that the listing selects.
    fn stale_follow(
        &self,
        context: &dyn ViewContext,
        pending: &crate::embeds::PendingFollow,
        hosted: bool,
    ) -> Option<&'static str> {
        if hosted && !self.serves(pending.reader) {
            return Some("the reader closed");
        }
        let current = context
            .with_widget(pending.reader, |reader: &Markdown| Ok(reader.epoch()))
            .ok();
        if current != Some(pending.epoch) {
            return Some("the document changed");
        }
        if hosted {
            return None;
        }
        let owns_view = self.view_pane == ViewPane::Markdown
            && self.current_pane().is_none()
            && self
                .markdown_document
                .as_ref()
                .is_some_and(|(epoch, path)| {
                    *epoch == pending.epoch && self.selected_path().as_ref() == Some(path)
                });
        (!owns_view).then_some("the view moved on")
    }

    /// Show `pane`'s tab under `label`, with `footer` while it shows, as for
    /// a pane whose use changed. A pane that is no tab changes nothing.
    pub fn relabel_tab(
        &mut self,
        context: &mut dyn Context,
        pane: NodeId,
        label: impl Into<String>,
        footer: PaneFooter,
    ) -> Result<()> {
        let Some(tab) = self.tabs.panes.iter_mut().find(|tab| tab.pane.node == pane) else {
            return Ok(());
        };
        tab.label = label.into();
        tab.pane.footer = footer;
        self.sync_tab_bar(context)?;
        self.sync_column_bar(context)
    }

    /// Serve the reader `reader`, which a host mounts on the file at `path`:
    /// load what its documents embed, and check their links, as for the
    /// view's reader. A link it follows moves the browser to the file the
    /// link names. The host stops the service with [`Self::release_reader`]
    /// before it removes the reader.
    pub fn serve_reader(
        &mut self,
        context: &mut dyn Context,
        reader: TypedId<Markdown>,
        path: PathBuf,
    ) -> Result<()> {
        self.require_browser()?;
        self.release_reader(reader);
        let wake = context.wake_handle(PollLifetime::Node)?;
        let events = context.with_widget_mut(reader, |reader: &mut Markdown, _| {
            Ok(reader.serve(&[EventKind::Follow, EventKind::Resource], wake))
        })?;
        self.hosted_readers.push(crate::embeds::HostedReader {
            node: reader.into(),
            path,
            events,
        });
        Ok(())
    }

    /// Stop serving the reader `reader`. What it asked for and the worker has
    /// not answered goes unanswered, as does what a stopped worker held for
    /// it.
    pub fn release_reader(&mut self, reader: impl Into<NodeId>) {
        let reader = reader.into();
        self.hosted_readers.retain(|hosted| hosted.node != reader);
        let links = &mut self.links;
        links.follows.retain(|pending| pending.reader != reader);
        links.orphaned.retain(|pending| pending.reader != reader);
        links.loads.retain(|(asked, _)| *asked != reader);
        links.lost.retain(|(asked, _)| *asked != reader);
    }

    /// Share Markdown preparation with the host, or inject a deterministic
    /// driver.
    #[must_use]
    pub fn with_markdown_executor(
        mut self,
        executor: canopy_markdown::executor::MarkdownExecutor,
    ) -> Self {
        self.markdown_executor = executor;
        self
    }

    /// Finish a followed link once the worker found where it leads: every
    /// pane moves to the file it names, and the view reveals its heading or
    /// block anchor once the file shows. A follow whose reader has since
    /// gone, changed its document, or, for the view's reader, given up the
    /// view goes nowhere.
    pub(crate) fn finish_follow(
        &mut self,
        context: &mut dyn Context,
        pending: &crate::embeds::PendingFollow,
        resolution: crate::links::Resolution,
    ) -> Reply {
        let hosted = self
            .nodes()
            .is_ok_and(|nodes| nodes.markdown != pending.reader);
        if let Some(reason) = self.stale_follow(context, pending, hosted) {
            return Reply::Refused(reason.into());
        }
        let link = &pending.link;
        let target = match resolution {
            crate::links::Resolution::Found(target) => target,
            crate::links::Resolution::Missing => return Reply::Missing,
            crate::links::Resolution::Indeterminate(reason) => {
                return Reply::Failed(format!("nothing named {} ({reason})", link.path));
            }
        };
        let origin = self.live_location(context);
        let name = target
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        let file = !target.is_dir() && name.is_some();
        let parent = target.parent().filter(|_| file);
        let navigated = match parent {
            Some(parent) => self.go_to(context, parent, name.as_deref()),
            None => self.go_to(context, &target, None),
        };
        if let Err(error) = navigated {
            return Reply::Failed(error.message());
        }
        // A file the listing hides, such as a dotfile, cannot be shown.
        if file
            && !self.flat()
            && self
                .selected_entry()
                .is_none_or(|entry| Some(&entry.name) != name.as_ref())
        {
            return Reply::Failed(format!(
                "{} is hidden from the listing",
                name.unwrap_or_default()
            ));
        }
        self.record_jump(context, origin);
        // A link followed from a hosted reader shows the view, which a tab
        // of the reader's host may cover.
        if hosted && let Err(error) = self.activate_tab(context, 0) {
            return Reply::Failed(error.message());
        }
        // The anchor waits for the target itself, as the listing names it.
        let shown = parent
            .and_then(|parent| fs::canonicalize(parent).ok())
            .zip(name)
            .map(|(parent, name)| parent.join(name));
        self.pending_view =
            link.fragment
                .clone()
                .zip(shown)
                .map(|(anchor, path)| crate::trajectory::PendingView {
                    path,
                    target: crate::trajectory::PendingTarget::Anchor(anchor),
                });
        if self.pending_view.is_some()
            && let Err(error) = context.request_poll()
        {
            return Reply::Failed(error.message());
        }
        Reply::Found
    }

    /// Acknowledge a link only for the document that still shows. The
    /// embedding host owns navigation and reports any resolution errors.
    pub(crate) fn poll_preview_links(&mut self, context: &mut dyn Context) -> Result<()> {
        let Some(events) = &self.reader_events else {
            return Ok(());
        };
        for event in events.take() {
            let ReaderEvent::Follow(request) = event else {
                continue;
            };
            let current =
                context.with_widget_mut(self.nodes()?.markdown, |reader: &mut Markdown, ctx| {
                    let current =
                        reader.epoch() == request.epoch && self.view_pane == ViewPane::Markdown;
                    reader.reply(ctx, request.id, Reply::Found)?;
                    Ok(current)
                })?;
            if current {
                let mut target = request.link.path;
                if let Some(fragment) = request.link.fragment {
                    target.push('#');
                    target.push_str(&fragment);
                }
                self.preview_link = Some(target);
                self.wake_host();
            }
        }
        Ok(())
    }

    /// Observe the Markdown readers: the search of the view's, what each one
    /// sent, and a pending view position.
    pub(crate) fn poll_markdown(&mut self, context: &mut dyn Context) -> Result<()> {
        self.poll_search(context)?;
        self.follow_markdown_links(context)?;
        self.take_reader_events(context)?;
        self.poll_markdown_embeds(context)?;
        self.apply_pending_view(context)
    }

    /// Take what the view's reader and the hosted ones sent, each reader's
    /// events in the order that they happened.
    fn take_reader_events(&mut self, context: &mut dyn Context) -> Result<()> {
        let main = self.nodes()?.markdown;
        let events: Vec<(NodeId, ReaderEvent)> = self
            .reader_events
            .iter()
            .map(|events| (main, events))
            .chain(
                self.hosted_readers
                    .iter()
                    .map(|hosted| (hosted.node, &hosted.events)),
            )
            .flat_map(|(node, events)| events.take().into_iter().map(move |event| (node, event)))
            .collect();
        let mut jumps = Vec::new();
        for (node, event) in events {
            match event {
                ReaderEvent::Jump(left) => jumps.push(left),
                ReaderEvent::Follow(request) => {
                    self.follow_through_worker(context, node, request)?;
                }
                ReaderEvent::Resource(request) => {
                    self.load_through_worker(context, node, request)?;
                }
                // The browser takes no edits.
                ReaderEvent::Edit(_) => {}
            }
        }
        self.record_reader_jumps(context, jumps);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use canopy::{
        CanopyBuilder, NodeId, Register, ViewContext, Widget,
        geom::{Point, Size},
        layout::FrameMode,
        style::themes,
        testing::harness::Harness,
    };
    use canopy_widgets::Root;
    use tempfile::tempdir;

    use super::*;
    use crate::{
        entry::DIRECTORY_ENTRY_LIMIT,
        test_support::{browser, colors_of, column_of, footer, test_tree},
    };

    #[test]
    fn the_footer_shows_host_segments() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("notes.txt"), "text\n")?;
        let mut harness = browser(root.path(), 120, 10)?;
        harness.render()?;
        assert!(
            !footer(&harness).contains("project"),
            "a host with no items adds nothing, got {:?}",
            footer(&harness)
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, _context| {
            selector.set_footer_items(vec![
                StatusItem::new("project")
                    .span("file_select/header/name", " project")
                    .span("text", " [1 file]"),
            ]);
            Ok(())
        })?;
        harness.render()?;
        let line = footer(&harness);
        assert!(
            line.contains(" project [1 file]"),
            "host runs lead the line, got {line:?}"
        );
        assert_eq!(
            colors_of(&harness, "project").map(|(fg, _)| fg),
            Some(themes::default_dark().accent),
            "a run resolves its own style"
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.enter_view(context)
        })?;
        harness.render()?;
        assert!(
            !footer(&harness).contains("project"),
            "the view alone hides host items, got {:?}",
            footer(&harness)
        );

        harness.with_root_widget_context(|selector: &mut FileSelect, context| {
            selector.set_panes(context, 3)
        })?;
        harness.render()?;
        assert!(
            footer(&harness).contains(" project"),
            "three panes restore them, got {:?}",
            footer(&harness)
        );
        Ok(())
    }
    /// Provide `pane` as the diff view, which applies, and show it.
    fn provide_diff(
        browser: &mut FileSelect,
        context: &mut dyn Context,
        pane: NodeId,
        keys: PaneKeys,
    ) -> Result<()> {
        let footer = PaneFooter {
            focused: " pane".into(),
            unfocused: " browser".into(),
        };
        browser.provide_view(context, View::Diff, pane, footer, keys)?;
        browser.set_view_applies(View::Diff, true);
        browser.sync_views(context)
    }

    #[test]
    fn withdrawing_the_focused_pane_returns_the_keyboard_to_the_browser() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("notes.txt"), "text\n")?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;
        let pane = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let pane: NodeId = context.create_detached(FocusablePane)?.into();
            provide_diff(browser, context, pane, PaneKeys::Own)?;
            context.set_focus(pane)?;
            Ok(pane)
        })?;
        harness.render()?;
        assert_eq!(
            harness.canopy.with_root_view(|view| view.focused_node()),
            Some(pane)
        );

        // The browser's callback holds its widget during the withdrawal, so
        // the browser takes the keyboard back once the callback returns.
        let withdrawn = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.withdraw_view(context, View::Diff)
        })?;
        assert_eq!(withdrawn, Some(pane), "the host gets its pane back");
        assert_eq!(
            harness.canopy.with_root_view(|view| view.focused_node()),
            Some(harness.root)
        );
        Ok(())
    }

    #[test]
    fn a_replaced_view_that_showed_gives_way_until_it_applies() -> anyhow::Result<()> {
        use canopy_widgets::Text;

        let root = tempdir()?;
        fs::write(root.path().join("notes.txt"), "text\n")?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;
        let shown = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let pane: NodeId = context.create_detached(Text::new("first"))?.into();
            provide_diff(browser, context, pane, PaneKeys::View)?;
            assert_eq!(browser.shown_view(), Some(View::Diff));
            let pane: NodeId = context.create_detached(Text::new("second"))?.into();
            let footer = PaneFooter {
                focused: " pane".into(),
                unfocused: " browser".into(),
            };
            browser.provide_view(context, View::Diff, pane, footer, PaneKeys::View)?;
            Ok(browser.shown_view())
        })?;
        assert_eq!(shown, Some(View::Raw), "the new pane does not apply yet");
        harness.render()?;
        assert!(harness.tbuf().contains_text("text"));
        Ok(())
    }

    #[test]
    fn a_provided_view_shows_on_the_files_it_applies_to() -> anyhow::Result<()> {
        use canopy_widgets::Text;

        let root = tempdir()?;
        fs::create_dir(root.path().join("child"))?;
        fs::write(root.path().join("notes.txt"), "text\n")?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;
        let pane = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "notes.txt".into())?;
            let pane: NodeId = context.create_detached(Text::new("pane contents"))?.into();
            provide_diff(browser, context, pane, PaneKeys::View)?;
            Ok(pane)
        })?;
        harness.render()?;
        assert!(
            harness.tbuf().contains_text("pane contents"),
            "the provided view leads the order"
        );
        assert!(footer(&harness).contains("browser"), "with its own footer");
        let shown = |harness: &mut Harness| {
            harness.with_root_widget(|browser: &mut FileSelect| {
                (browser.view(), browser.current_pane())
            })
        };
        assert_eq!(shown(&mut harness), ("diff".into(), Some(pane)));

        // A directory has no diff, so its listing shows.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "child".into())
        })?;
        harness.render()?;
        assert!(!harness.tbuf().contains_text("pane contents"));
        assert_eq!(shown(&mut harness), ("pretty".into(), None));

        // A pick of raw shows the file's text, until the pick clears.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "notes.txt".into())?;
            browser.pick_view(context, Some("raw".into()))
        })?;
        harness.render()?;
        assert_eq!(shown(&mut harness), ("raw".into(), None));
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.pick_view(context, None)
        })?;
        assert_eq!(shown(&mut harness), ("diff".into(), Some(pane)));

        // A view that no longer applies gives way to the order.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_view_applies(View::Diff, false);
            browser.sync_views(context)
        })?;
        harness.render()?;
        assert_eq!(shown(&mut harness), ("raw".into(), None));
        assert!(!harness.tbuf().contains_text("pane contents"));
        assert!(
            !footer(&harness).contains("browser"),
            "the pane's footer goes"
        );
        Ok(())
    }

    #[test]
    fn a_provided_view_that_yields_to_images_shows_them_unless_picked() -> anyhow::Result<()> {
        use canopy_widgets::Text;

        let root = tempdir()?;
        fs::write(root.path().join("notes.txt"), "text\n")?;
        fs::write(root.path().join("photo.png"), b"\x89PNG")?;
        fs::write(
            root.path().join("drawing.svg"),
            r#"<svg xmlns="http://www.w3.org/2000/svg"/>"#,
        )?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;
        let pane = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let pane: NodeId = context.create_detached(Text::new("pane contents"))?.into();
            provide_diff(browser, context, pane, PaneKeys::View)?;
            browser.set_view_yields_to_images(View::Diff, true);
            browser.sync_views(context)?;
            Ok(pane)
        })?;
        let mut shown = |name: &str| {
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                browser.select_named(context, name.into())?;
                Ok((browser.view(), browser.current_pane()))
            })
        };
        assert_eq!(
            shown("photo.png")?,
            ("pretty".into(), None),
            "the image shows"
        );
        assert_eq!(
            shown("drawing.svg")?,
            ("diff".into(), Some(pane)),
            "a drawing's diff has text"
        );
        assert_eq!(shown("notes.txt")?, ("diff".into(), Some(pane)));

        // The image offers the view, and a pick or a step shows it.
        let picked = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "photo.png".into())?;
            let offered = browser.views();
            browser.next_view(context)?;
            let stepped = browser.view();
            browser.pick_view(context, None)?;
            Ok((offered, stepped, browser.view()))
        })?;
        assert_eq!(
            picked,
            (
                vec!["diff".into(), "pretty".into()],
                "diff".into(),
                "pretty".into()
            )
        );

        // A view that does not yield shows on an image too.
        let shown = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_view_yields_to_images(View::Diff, false);
            browser.sync_views(context)?;
            Ok(browser.view())
        })?;
        assert_eq!(shown, "diff");
        Ok(())
    }

    #[test]
    fn the_footer_follows_the_attached_pane() -> anyhow::Result<()> {
        let root = tempdir()?;
        let selector = FileSelect::new(root.path())?;
        let pane = PaneFooter {
            focused: " pane".into(),
            unfocused: " browser".into(),
        };
        assert_eq!(selector.status_text(Some((&pane, true))), " pane");
        assert_eq!(selector.status_text(Some((&pane, false))), " browser");
        assert_eq!(selector.status_text(None), "");
        Ok(())
    }
    #[test]
    fn the_help_hint_keeps_the_right_edge() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::write(root.path().join("notes.txt"), "text\n")?;
        // A real Root hosts the browser, because a hint names a key only while
        // its command has a target that shows.
        let mut canopy = CanopyBuilder::new()
            .configure(|setup| {
                Root::register(setup)?;
                FileSelect::register(setup)
            })
            .script(
                "help",
                r#"canopy.bind({ key = "Ctrl+g", description = "Help", action = command.root.toggle_help() })"#,
            )
            .build()?;
        Root::new().install(&mut canopy, FileSelect::new(root.path())?)?;
        let mut harness = Harness::from_canopy(canopy, Size::new(50, 10))?;
        harness.canopy.set_theme(themes::default_dark());
        harness.render()?;
        let footer = footer(&harness);
        assert!(
            footer.ends_with("ctrl+g: help"),
            "the hint keeps the right edge, got {footer:?}"
        );
        assert_eq!(
            column_of(&harness, "ctrl+g: help"),
            Some(38),
            "the hint ends at the last column"
        );
        // Every cell shares the status background, so the bar reads as one
        // line with no spacer cell beside the key.
        let y = u32::try_from(harness.tbuf().lines().len() - 1)?;
        for x in 0..50 {
            let cell = harness.buf().get(Point { x, y }).expect("the footer row");
            assert_eq!(
                cell.style.bg,
                themes::default_dark().panel_bg,
                "the footer background is solid at column {x}"
            );
        }
        assert_eq!(
            colors_of(&harness, "ctrl+g"),
            Some((
                themes::default_dark().accent,
                themes::default_dark().panel_bg
            )),
            "the key takes the accent"
        );
        Ok(())
    }
    #[test]
    fn a_truncated_directory_notes_the_limit_in_the_footer() -> anyhow::Result<()> {
        let mut selector = FileSelect::new(test_tree())?;
        assert!(!selector.status_text(None).contains("entries"));
        let mut truncated = (*selector.directory).clone();
        truncated.truncated = true;
        selector.directory.replace(truncated);
        assert!(
            selector
                .status_text(None)
                .contains(&format!("{DIRECTORY_ENTRY_LIMIT}+ entries"))
        );
        Ok(())
    }

    /// A pane that takes focus, as a terminal does.
    struct FocusablePane;

    impl Widget for FocusablePane {
        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }
    }

    /// A pane with a status item, as an editor names its document.
    struct StatusPane;

    impl Widget for StatusPane {
        fn status(&self, _ctx: &dyn ViewContext) -> Vec<StatusItem> {
            vec![StatusItem::new("pane").at_end().span("value", "pane item")]
        }
    }

    #[test]
    fn a_tab_pane_puts_its_items_in_place_of_the_views() -> anyhow::Result<()> {
        let (_root, mut harness) = tab_site()?;
        harness.render()?;
        assert!(
            footer(&harness).contains("1 line"),
            "{:?}",
            footer(&harness)
        );

        add_tab(&mut harness, "pane", StatusPane, PaneKeys::View)?;
        harness.render()?;
        let line = footer(&harness);
        assert!(line.contains("pane item"), "{line:?}");
        assert!(!line.contains("1 line"), "the tab hides the view: {line:?}");

        on_browser(&mut harness, |browser, context| {
            browser.activate_tab(context, 0)
        })?;
        let line = footer(&harness);
        assert!(line.contains("1 line"), "{line:?}");
        assert!(!line.contains("pane item"), "{line:?}");
        Ok(())
    }

    /// Build a browser over a directory with a file and a child directory,
    /// with the file selected.
    fn tab_site() -> anyhow::Result<(tempfile::TempDir, Harness)> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("child"))?;
        fs::write(root.path().join("notes.txt"), "file text\n")?;
        let mut harness = browser(root.path(), 60, 10)?;
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "notes.txt".into())
        })?;
        Ok((root, harness))
    }

    /// Add `pane` as a tab called `label`, for the file of that name.
    fn add_tab<W: Widget + 'static>(
        harness: &mut Harness,
        label: &str,
        pane: W,
        keys: impl Into<PaneOptions>,
    ) -> anyhow::Result<NodeId> {
        Ok(
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                let node: NodeId = context.create_detached(pane)?.into();
                let footer = PaneFooter {
                    focused: format!(" {label}"),
                    unfocused: " browser".into(),
                };
                browser.add_tab(context, node, label, label.into(), footer, keys)?;
                Ok(node)
            })?,
        )
    }

    /// Run `command` on the browser.
    fn on_browser(
        harness: &mut Harness,
        command: impl FnOnce(&mut FileSelect, &mut dyn Context) -> Result<()>,
    ) -> anyhow::Result<()> {
        harness.with_root_widget_context(command)?;
        harness.render()?;
        Ok(())
    }

    /// Return the active tab, and the attached pane that shows.
    fn tab_state(harness: &mut Harness) -> (usize, Option<NodeId>) {
        harness.with_root_widget(|browser: &mut FileSelect| {
            (browser.active_tab(), browser.current_pane())
        })
    }

    #[test]
    fn centered_mode_centers_a_provided_view_and_a_tab_fills() -> anyhow::Result<()> {
        use canopy_widgets::Text;

        let (_root, mut harness) = tab_site()?;
        on_browser(&mut harness, FileSelect::toggle_centered)?;
        // Return how far `node` starts into the attached frame, and how much
        // narrower than the frame it is.
        let inset = |harness: &mut Harness, node: NodeId| -> anyhow::Result<(i64, i64)> {
            Ok(
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    let frame = context.view_of(browser.nodes()?.attached).expect("frame");
                    let pane = context.view_of(node).expect("pane");
                    Ok((
                        i64::from(pane.outer.tl.x) - i64::from(frame.content.tl.x),
                        i64::from(frame.content.w) - i64::from(pane.outer.w),
                    ))
                })?,
            )
        };

        // A provided view stands in for the view, and centers as it does.
        let provided = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let node: NodeId = context.create_detached(Text::new("provided"))?.into();
            provide_diff(browser, context, node, PaneKeys::View)?;
            Ok(node)
        })?;
        harness.render()?;
        let (start, _) = inset(&mut harness, provided)?;
        assert!(start > 0, "the provided view centers: {start}");

        // A tab is a tool of its own, such as an audio editor, and fills the
        // frame, however narrow its content.
        let tab = add_tab(&mut harness, "pane", Text::new("tab"), PaneKeys::View)?;
        harness.render()?;
        assert_eq!(inset(&mut harness, tab)?, (0, 0), "the tab fills");

        // The view's tab centers its provided view again.
        on_browser(&mut harness, |browser, context| {
            browser.activate_tab(context, 0)
        })?;
        assert_eq!(inset(&mut harness, provided)?.0, start);
        Ok(())
    }

    #[test]
    fn tabs_cycle_through_the_view_and_each_pane() -> anyhow::Result<()> {
        use canopy_widgets::Text;

        let (_root, mut harness) = tab_site()?;
        let labels = |harness: &mut Harness| {
            harness.with_root_widget(|browser: &mut FileSelect| browser.tab_labels())
        };
        assert!(labels(&mut harness).is_empty(), "the view alone has no bar");
        assert!(!harness.tbuf().contains_text(" view "));

        let one = add_tab(&mut harness, "one", Text::new("first pane"), PaneKeys::View)?;
        let two = add_tab(
            &mut harness,
            "two",
            Text::new("second pane"),
            PaneKeys::View,
        )?;
        harness.render()?;
        assert_eq!(labels(&mut harness), ["view", "one", "two"]);
        assert_eq!(tab_state(&mut harness), (2, Some(two)), "a new tab shows");
        assert!(harness.tbuf().contains_text(" view   one   two "));
        assert!(harness.tbuf().contains_text("second pane"));

        on_browser(&mut harness, |browser, context| {
            browser.cycle_tab(context, 1)
        })?;
        assert_eq!(
            tab_state(&mut harness),
            (0, None),
            "the cycle wraps to the view"
        );
        assert!(harness.tbuf().contains_text("file text"));
        on_browser(&mut harness, |browser, context| {
            browser.cycle_tab(context, 1)
        })?;
        assert_eq!(tab_state(&mut harness), (1, Some(one)));
        assert!(harness.tbuf().contains_text("first pane"));
        on_browser(&mut harness, |browser, context| {
            browser.cycle_tab(context, -2)
        })?;
        assert_eq!(
            tab_state(&mut harness),
            (2, Some(two)),
            "back past the view"
        );
        on_browser(&mut harness, |browser, context| {
            browser.select_tab(context, 9)
        })?;
        assert_eq!(tab_state(&mut harness), (2, Some(two)), "an index clamps");

        // The tabs stay as the browser moves. A move of the listing's
        // selection brings the view's tab forward, and the tab keys bring a
        // tab back.
        on_browser(&mut harness, |browser, context| {
            browser.select_tab(context, 1)
        })?;
        on_browser(&mut harness, |browser, context| {
            browser.select_named(context, "child".into())?;
            browser.open_selected(context)
        })?;
        assert_eq!(
            labels(&mut harness),
            ["view", "one", "two"],
            "the tabs stay"
        );
        assert_eq!(
            tab_state(&mut harness),
            (0, None),
            "the view's tab follows the listing"
        );
        on_browser(&mut harness, |browser, context| {
            browser.cycle_tab(context, 1)
        })?;
        assert_eq!(tab_state(&mut harness), (1, Some(one)));
        assert!(harness.tbuf().contains_text("first pane"));
        // A refresh that keeps the selection leaves the tab in front.
        on_browser(&mut harness, FileSelect::refresh)?;
        assert_eq!(tab_state(&mut harness), (1, Some(one)));
        on_browser(&mut harness, FileSelect::open_parent)?;
        assert_eq!(tab_state(&mut harness), (0, None));

        // A tab that goes gives its place to the tab before it.
        on_browser(&mut harness, |browser, context| {
            browser.select_named(context, "notes.txt".into())?;
            browser.remove_tab(context, one).map(|_| ())
        })?;
        assert_eq!(labels(&mut harness), ["view", "two"]);
        assert_eq!(tab_state(&mut harness), (0, None));
        on_browser(&mut harness, |browser, context| {
            browser.select_tab(context, 1)
        })?;
        on_browser(&mut harness, |browser, context| {
            browser.remove_tab(context, two).map(|_| ())
        })?;
        assert_eq!(labels(&mut harness), [] as [String; 0]);
        assert_eq!(tab_state(&mut harness), (0, None));
        assert!(!harness.tbuf().contains_text(" view "), "the bar goes");
        assert!(harness.tbuf().contains_text("file text"));
        Ok(())
    }

    #[test]
    fn a_cover_stands_in_for_the_view_of_its_file_until_the_selection_leaves() -> anyhow::Result<()>
    {
        use canopy_widgets::Text;

        let (_root, mut harness) = tab_site()?;
        let cover = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            let path = browser.selected_path().expect("a selected file");
            let node: NodeId = context.create_detached(Text::new("cover text"))?.into();
            let footer = PaneFooter {
                focused: " edit".into(),
                unfocused: " browser".into(),
            };
            browser.cover_view(context, node, path, footer, PaneKeys::View)?;
            Ok(node)
        })?;
        harness.render()?;
        let state = |harness: &mut Harness| {
            harness.with_root_widget(|browser: &mut FileSelect| {
                (browser.current_pane(), browser.left_cover())
            })
        };
        assert!(harness.tbuf().contains_text("cover text"));
        assert!(!harness.tbuf().contains_text("file text"));
        assert_eq!(state(&mut harness), (Some(cover), None));
        assert!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.tab_labels().is_empty()),
            "a cover is no tab"
        );

        // The selection leaves the file: the view shows again, and the
        // cover waits for the host.
        on_browser(&mut harness, |browser, context| {
            browser.select_named(context, "child".into())
        })?;
        assert!(!harness.tbuf().contains_text("cover text"));
        assert_eq!(state(&mut harness), (None, Some(cover)));
        // A return to the file leaves the cover waiting: the host decides.
        on_browser(&mut harness, |browser, context| {
            browser.select_named(context, "notes.txt".into())
        })?;
        assert!(harness.tbuf().contains_text("file text"));
        let taken = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.uncover_view(context)
        })?;
        assert_eq!(taken, Some(cover));
        assert_eq!(state(&mut harness), (None, None));
        Ok(())
    }

    #[test]
    fn visible_editors_reserve_a_caption_before_the_first_edit() -> anyhow::Result<()> {
        use canopy_widgets::Text;

        for mode in [FrameMode::Gutters, FrameMode::Precise, FrameMode::Glyphs] {
            let (_root, mut harness) = tab_site()?;
            harness.canopy.set_frame_mode(mode);
            let editor = add_tab(
                &mut harness,
                "editor",
                Text::new("edit"),
                PaneKeys::Own.with_edit_tracking(),
            )?;
            harness.render()?;
            let header = |h: &mut Harness| -> anyhow::Result<(i32, u32)> {
                Ok(
                    h.with_root_widget_context(|browser: &mut FileSelect, context| {
                        let columns = context.view_of(browser.nodes()?.columns).expect("columns");
                        let inset = columns.content.tl.y - columns.outer.tl.y;
                        Ok((inset, columns.frame.expect("framed columns").header.h))
                    })?,
                )
            };
            // The edit marker shares the top rule in every mode. Reserving
            // it keeps the rule centered before the first edit and after save.
            let reserved = (1, 1);
            assert_eq!(header(&mut harness)?, reserved);
            for edited in [true, false] {
                on_browser(&mut harness, |browser, context| {
                    browser.set_pane_edited(context, editor, edited)
                })?;
                assert_eq!(header(&mut harness)?, reserved);
                assert_eq!(harness.tbuf().contains_text("● edited"), edited);
            }
            let plain = (1, 0);
            on_browser(&mut harness, |browser, context| {
                browser.select_tab(context, 0)
            })?;
            assert_eq!(header(&mut harness)?, plain);
            on_browser(&mut harness, FileSelect::toggle_split)?;
            assert_eq!(header(&mut harness)?, reserved);
            on_browser(&mut harness, |browser, context| {
                browser.remove_tab(context, editor).map(drop)
            })?;
            assert_eq!(header(&mut harness)?, plain);
        }
        Ok(())
    }

    #[test]
    fn an_edited_pane_marks_its_tab_and_the_frame_of_its_column() -> anyhow::Result<()> {
        use canopy_widgets::{Columns, Text};

        let (_root, mut harness) = tab_site()?;
        let one = add_tab(&mut harness, "one", Text::new("first pane"), PaneKeys::View)?;
        add_tab(
            &mut harness,
            "two",
            Text::new("second pane"),
            PaneKeys::View,
        )?;
        let mark = |harness: &mut Harness, edited: bool| {
            on_browser(harness, |browser, context| {
                browser.set_pane_edited(context, one, edited)
            })
        };
        // The frame labels of the view region and of the tabs region.
        let frames = |harness: &mut Harness| -> anyhow::Result<[Option<String>; 2]> {
            Ok(
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    let nodes = browser.nodes()?;
                    context.with_widget(nodes.columns, |columns: &Columns| {
                        Ok([nodes.region, nodes.tabs_region]
                            .map(|region| columns.label(region).map(str::to_owned)))
                    })
                })?,
            )
        };
        let edited = Some("● edited".to_owned());

        // A tab behind another marks its label alone.
        mark(&mut harness, true)?;
        assert!(harness.tbuf().contains_text(" one ● "));
        assert_eq!(frames(&mut harness)?, [None, None]);
        assert!(!harness.tbuf().contains_text("● edited"));

        // The tab that shows marks the frame of its column too.
        on_browser(&mut harness, |browser, context| {
            browser.select_tab(context, 1)
        })?;
        assert_eq!(frames(&mut harness)?, [edited.clone(), None]);
        assert!(harness.tbuf().contains_text("● edited"));
        on_browser(&mut harness, |browser, context| {
            browser.select_tab(context, 0)
        })?;
        assert_eq!(
            frames(&mut harness)?,
            [None, None],
            "the view shows unmarked"
        );

        // In split mode, the mark moves to the frame of the tabs column.
        on_browser(&mut harness, FileSelect::toggle_split)?;
        assert_eq!(frames(&mut harness)?, [None, edited]);
        assert!(harness.tbuf().contains_text(" one ● "));

        // The host clears the mark.
        mark(&mut harness, false)?;
        assert_eq!(frames(&mut harness)?, [None, None]);
        assert!(!harness.tbuf().contains_text("●"));
        Ok(())
    }

    #[test]
    fn split_mode_titles_the_tabs_column_with_the_path_of_its_tab() -> anyhow::Result<()> {
        use canopy_widgets::{Columns, Text};

        let (_root, mut harness) = tab_site()?;
        harness.canopy.set_frame_mode(FrameMode::Glyphs);
        harness.render()?;
        add_tab(&mut harness, "one", Text::new("first pane"), PaneKeys::View)?;
        add_tab(
            &mut harness,
            "two",
            Text::new("second pane"),
            PaneKeys::View,
        )?;
        let title = |harness: &mut Harness| -> anyhow::Result<Option<String>> {
            Ok(
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    let nodes = browser.nodes()?;
                    context.with_widget(nodes.columns, |columns: &Columns| {
                        Ok(columns.title(nodes.tabs_region).map(str::to_owned))
                    })
                })?,
            )
        };
        assert_eq!(title(&mut harness)?, None, "the tab bar names the tabs");

        on_browser(&mut harness, FileSelect::toggle_split)?;
        assert_eq!(title(&mut harness)?.as_deref(), Some("two"));
        assert!(
            harness.tbuf().contains_text("─ two ─"),
            "the frame shows it"
        );
        on_browser(&mut harness, |browser, context| {
            browser.cycle_tab(context, 1)
        })?;
        assert_eq!(
            title(&mut harness)?.as_deref(),
            Some("one"),
            "the title follows the tab"
        );
        assert!(harness.tbuf().contains_text("─ one ─"));

        on_browser(&mut harness, FileSelect::toggle_split)?;
        assert_eq!(title(&mut harness)?, None);
        Ok(())
    }

    #[test]
    fn split_mode_shows_the_tabs_in_a_column_beside_the_view() -> anyhow::Result<()> {
        use canopy_widgets::Text;

        let (_root, mut harness) = tab_site()?;
        let one = add_tab(&mut harness, "one", Text::new("first pane"), PaneKeys::View)?;
        let two = add_tab(
            &mut harness,
            "two",
            Text::new("second pane"),
            PaneKeys::View,
        )?;
        on_browser(&mut harness, FileSelect::toggle_split)?;
        let parent = harness.with_root_widget(|browser: &mut FileSelect| {
            browser.nodes().map(|nodes| nodes.parent)
        })?;
        let state = |harness: &mut Harness| {
            let parent_width = harness
                .canopy
                .with_root_view(|view| view.view_of(parent).map_or(0, |view| view.outer.w));
            harness.with_root_widget(|browser: &mut FileSelect| {
                (
                    browser.split_shown(),
                    browser.shown_tab(),
                    browser.current_pane(),
                    parent_width > 0,
                )
            })
        };
        // The view shows beside the tab, without its bar, and the parent
        // listing keeps its column, so three columns become four.
        assert_eq!(state(&mut harness), (true, Some(two), None, true));
        assert!(harness.tbuf().contains_text("file text"));
        assert!(harness.tbuf().contains_text("second pane"));
        assert!(harness.tbuf().contains_text(" one   two "));
        assert!(!harness.tbuf().contains_text(" view "));

        // A tab that changes its label shows the new one in the column's bar.
        for (label, bar) in [("uno", " uno   two "), ("one", " one   two ")] {
            on_browser(&mut harness, |browser, context| {
                browser.relabel_tab(context, one, label, PaneFooter::default())
            })?;
            assert!(harness.tbuf().contains_text(bar), "the bar shows {label}");
        }

        // The tab keys step among the persistent tabs alone, and the view's
        // tab number shows nothing new.
        on_browser(&mut harness, |browser, context| {
            browser.cycle_tab(context, 1)
        })?;
        assert_eq!(
            state(&mut harness).1,
            Some(one),
            "the step wraps past the view"
        );
        assert!(harness.tbuf().contains_text("first pane"));
        on_browser(&mut harness, |browser, context| {
            browser.select_tab(context, 0)
        })?;
        assert_eq!(state(&mut harness).1, Some(one));
        on_browser(&mut harness, |browser, context| {
            browser.select_column_tab(context, 1)
        })?;
        assert_eq!(state(&mut harness).1, Some(two));

        // The listing moves the view alone.
        on_browser(&mut harness, |browser, context| {
            browser.select_named(context, "child".into())
        })?;
        assert_eq!(state(&mut harness).1, Some(two), "the tab stays");

        // Off again, the tab returns to the view region behind the view,
        // and on again, the tabs column shows the tab that showed last.
        on_browser(&mut harness, FileSelect::toggle_split)?;
        assert_eq!(state(&mut harness), (false, None, None, true));
        assert!(harness.tbuf().contains_text(" view   one   two "));
        on_browser(&mut harness, FileSelect::toggle_split)?;
        assert_eq!(state(&mut harness).1, Some(two));

        // A lone tab shows without a bar, and a second brings the bar back.
        on_browser(&mut harness, |browser, context| {
            browser.remove_tab(context, two).map(|_| ())
        })?;
        let bar = harness.with_root_widget(|browser: &mut FileSelect| {
            browser.nodes().map(|nodes| nodes.tabs_bar)
        })?;
        let bar_shown = |harness: &mut Harness| {
            harness
                .canopy
                .with_root_view(|view| view.view_of(bar).is_some_and(|view| !view.is_empty()))
        };
        assert_eq!(state(&mut harness), (true, Some(one), None, true));
        assert!(harness.tbuf().contains_text("first pane"));
        assert!(!bar_shown(&mut harness));
        let two = add_tab(
            &mut harness,
            "two",
            Text::new("second pane"),
            PaneKeys::View,
        )?;
        harness.render()?;
        assert!(harness.tbuf().contains_text(" one   two "));
        assert!(bar_shown(&mut harness));
        on_browser(&mut harness, |browser, context| {
            browser.remove_tab(context, two).map(|_| ())
        })?;
        assert!(!bar_shown(&mut harness));

        // The last tab that goes closes the column, and the parent stays.
        on_browser(&mut harness, |browser, context| {
            browser.remove_tab(context, one).map(|_| ())
        })?;
        assert_eq!(state(&mut harness), (false, None, None, true));
        Ok(())
    }

    #[test]
    fn the_keys_move_between_the_listing_the_view_and_the_tabs() -> anyhow::Result<()> {
        let (_root, mut harness) = tab_site()?;
        let focused = |harness: &Harness| harness.canopy.with_root_view(|view| view.focused_node());
        let region = harness
            .with_root_widget(|browser: &mut FileSelect| browser.nodes.map(|nodes| nodes.region));
        let pane = add_tab(&mut harness, "pane", FocusablePane, PaneKeys::Own)?;
        on_browser(&mut harness, FileSelect::toggle_split)?;
        assert_eq!(
            focused(&harness),
            Some(harness.root),
            "the listing keeps the keys"
        );

        on_browser(&mut harness, FileSelect::focus_tabs)?;
        assert_eq!(
            focused(&harness),
            Some(pane),
            "the tab's own pane takes them"
        );
        assert!(
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                Ok(browser.tabs_focused(context))
            })?
        );
        // The toggle leaves for the listing and returns to the column that
        // had the keys.
        on_browser(&mut harness, FileSelect::toggle_view_focus)?;
        assert_eq!(focused(&harness), Some(harness.root));
        on_browser(&mut harness, FileSelect::toggle_view_focus)?;
        assert_eq!(focused(&harness), Some(pane));
        on_browser(&mut harness, FileSelect::focus_view)?;
        assert_eq!(focused(&harness), region);
        on_browser(&mut harness, FileSelect::toggle_view_focus)?;
        on_browser(&mut harness, FileSelect::toggle_view_focus)?;
        assert_eq!(focused(&harness), region, "and to the view");

        // A tab key leaves the view the keys.
        let other = add_tab(&mut harness, "other", FocusablePane, PaneKeys::Own)?;
        assert_eq!(
            focused(&harness),
            Some(other),
            "a new tab takes the view's keys"
        );
        on_browser(&mut harness, FileSelect::focus_view)?;
        on_browser(&mut harness, |browser, context| {
            browser.cycle_tab(context, 1)
        })?;
        assert_eq!(focused(&harness), region, "the view keeps the keys");
        // Split mode off, the tabs column's keys go to its tab in the view
        // region.
        on_browser(&mut harness, FileSelect::focus_tabs)?;
        assert_eq!(focused(&harness), Some(pane));
        on_browser(&mut harness, FileSelect::toggle_split)?;
        assert_eq!(focused(&harness), Some(pane));
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.current_pane()),
            Some(pane)
        );
        Ok(())
    }

    #[test]
    fn a_tab_takes_the_keys_only_while_the_view_has_them() -> anyhow::Result<()> {
        let (_root, mut harness) = tab_site()?;
        let focused = |harness: &Harness| harness.canopy.with_root_view(|view| view.focused_node());
        let region = harness
            .with_root_widget(|browser: &mut FileSelect| browser.nodes.map(|nodes| nodes.region));
        let pane = add_tab(&mut harness, "pane", FocusablePane, PaneKeys::Own)?;
        assert_eq!(
            focused(&harness),
            Some(harness.root),
            "a tab added beside the listing leaves it the keys"
        );
        on_browser(&mut harness, |browser, context| {
            browser.cycle_tab(context, 1)
        })?;
        on_browser(&mut harness, |browser, context| {
            browser.cycle_tab(context, 1)
        })?;
        assert_eq!(focused(&harness), Some(harness.root));

        on_browser(&mut harness, FileSelect::enter_view)?;
        assert_eq!(focused(&harness), Some(pane));
        on_browser(&mut harness, |browser, context| {
            browser.cycle_tab(context, 1)
        })?;
        assert_eq!(focused(&harness), region, "the view's tab takes the keys");
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.panes()),
            1
        );
        on_browser(&mut harness, |browser, context| {
            browser.cycle_tab(context, 1)
        })?;
        assert_eq!(
            focused(&harness),
            Some(pane),
            "and the pane's tab takes them back"
        );

        on_browser(&mut harness, |browser, context| {
            browser.remove_tab(context, pane).map(|_| ())
        })?;
        assert_eq!(
            focused(&harness),
            region,
            "a focused tab that goes gives the view alone the keys"
        );
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.panes()),
            1,
            "the layout keeps the view alone"
        );
        Ok(())
    }

    #[test]
    fn a_tab_shown_under_a_modal_takes_the_keys_once_it_closes() -> anyhow::Result<()> {
        let (_root, mut harness) = tab_site()?;
        let focused = |harness: &Harness| harness.canopy.with_root_view(|view| view.focused_node());
        let pane = add_tab(&mut harness, "pane", FocusablePane, PaneKeys::Own)?;
        on_browser(&mut harness, |browser, context| {
            browser.select_tab(context, 0)
        })?;
        on_browser(&mut harness, FileSelect::view_switcher)?;
        on_browser(&mut harness, |browser, context| {
            assert!(browser.show_tab_of(context, pane)?, "the pane is a tab");
            Ok(())
        })?;
        assert_eq!(tab_state(&mut harness), (1, Some(pane)));
        assert_ne!(focused(&harness), Some(pane), "the modal keeps the keys");
        on_browser(&mut harness, |browser, context| {
            browser.switcher_session.close(context).map(drop)
        })?;
        assert_eq!(focused(&harness), Some(pane), "the tab takes the keys");
        Ok(())
    }

    #[test]
    fn a_click_on_a_tab_shows_it() -> anyhow::Result<()> {
        use canopy::input::mouse;
        use canopy_widgets::Text;

        use crate::test_support::mouse_at;

        let (_root, mut harness) = tab_site()?;
        let pane = add_tab(&mut harness, "pane", Text::new("pane text"), PaneKeys::View)?;
        harness.render()?;
        let lines = harness.tbuf().lines();
        let (y, line) = lines
            .iter()
            .enumerate()
            .find(|(_, line)| line.contains(" view   pane "))
            .expect("the bar shows");
        // The frame's sides are wider in bytes than in columns.
        let column = |text: &str| line[..line.find(text).expect("the tab")].chars().count();
        let x = column(" view ");
        mouse_at(
            &mut harness,
            mouse::Action::Down,
            i32::try_from(x + 1)?,
            i32::try_from(y)?,
        )?;
        harness.render()?;
        assert_eq!(tab_state(&mut harness), (0, None));
        assert!(harness.tbuf().contains_text("file text"));

        let x = column(" pane ");
        mouse_at(
            &mut harness,
            mouse::Action::Down,
            i32::try_from(x + 1)?,
            i32::try_from(y)?,
        )?;
        harness.render()?;
        assert_eq!(tab_state(&mut harness), (1, Some(pane)));
        Ok(())
    }

    #[test]
    fn removing_an_earlier_tab_keeps_the_last_tab() -> anyhow::Result<()> {
        use canopy_widgets::Text;

        let (_root, mut harness) = tab_site()?;
        let one = add_tab(&mut harness, "one", Text::new("one"), PaneKeys::View)?;
        let two = add_tab(&mut harness, "two", Text::new("two"), PaneKeys::View)?;
        add_tab(&mut harness, "three", Text::new("three"), PaneKeys::View)?;
        on_browser(&mut harness, |browser, context| {
            browser.select_tab(context, 2)?;
            browser.select_tab(context, 0)?;
            browser.remove_tab(context, one).map(drop)
        })?;
        on_browser(&mut harness, FileSelect::toggle_split)?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.shown_tab()),
            Some(two),
            "split mode shows the tab that showed last"
        );
        Ok(())
    }

    #[test]
    fn a_refused_tab_or_cover_of_a_provided_pane_leaves_it_in_place() -> anyhow::Result<()> {
        use canopy_widgets::Text;

        let (_root, mut harness) = tab_site()?;
        on_browser(&mut harness, |browser, context| {
            let pane: NodeId = context.create_detached(Text::new("diff"))?.into();
            provide_diff(browser, context, pane, PaneKeys::View)?;
            let footer = PaneFooter::default;
            let path = browser.selected_path().expect("the file");
            let added = browser.add_tab(
                context,
                pane,
                "diff",
                path.clone(),
                footer(),
                PaneKeys::View,
            );
            assert!(added.is_err(), "the browser holds the pane already");
            let covered = browser.cover_view(context, pane, path, footer(), PaneKeys::View);
            assert!(covered.is_err(), "the browser holds the pane already");
            browser
                .check_attached(context)
                .map_err(canopy::error::Error::Invalid)?;
            assert_eq!(browser.current_pane(), Some(pane), "the view still shows");
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn a_replaced_cover_leaves_the_tree_and_a_taken_cover_its_mark() -> anyhow::Result<()> {
        use canopy_widgets::Text;

        let (_root, mut harness) = tab_site()?;
        let cover = |harness: &mut Harness, text: &'static str| -> anyhow::Result<NodeId> {
            Ok(
                harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                    let path = browser.selected_path().expect("a selected file");
                    let node: NodeId = context.create_detached(Text::new(text))?.into();
                    browser.cover_view(
                        context,
                        node,
                        path,
                        PaneFooter::default(),
                        PaneKeys::View,
                    )?;
                    Ok(node)
                })?,
            )
        };
        let first = cover(&mut harness, "first")?;
        on_browser(&mut harness, |browser, context| {
            browser.set_pane_edited(context, first, true)
        })?;
        let second = cover(&mut harness, "second")?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            assert_eq!(
                context.parent_of(first),
                None,
                "the replaced cover is detached"
            );
            assert!(!browser.pane_edited(first), "and loses its mark");
            browser.set_pane_edited(context, second, true)?;
            assert_eq!(browser.uncover_view(context)?, Some(second));
            assert!(!browser.pane_edited(second), "a taken cover loses its mark");
            browser
                .check_attached(context)
                .map_err(canopy::error::Error::Invalid)
        })?;
        Ok(())
    }

    /// One operation of the tab search.
    #[derive(Clone, Copy, Debug)]
    enum TabOp {
        /// Add the tab pane, 0 or 1, as a tab.
        Add(usize),
        /// Remove the tab of the tab pane, 0 or 1.
        Remove(usize),
        /// Cover the view of the selected file with the cover pane.
        Cover,
        /// Take the cover away.
        Uncover,
        /// Step to the next tab.
        Step,
        /// Toggle split mode.
        Split,
        /// Show the tab at this index.
        Activate(usize),
        /// Toggle the edited mark of the tab pane, 0 or 1.
        Mark(usize),
        /// Select the other entry: the file, or the directory.
        Select,
    }

    impl TabOp {
        /// Every operation.
        const ALL: [Self; 12] = [
            Self::Add(0),
            Self::Add(1),
            Self::Remove(0),
            Self::Remove(1),
            Self::Cover,
            Self::Uncover,
            Self::Step,
            Self::Split,
            Self::Activate(0),
            Self::Activate(1),
            Self::Mark(0),
            Self::Select,
        ];

        /// Return whether the operation has tree effects that can fail.
        fn fallible(self) -> bool {
            matches!(
                self,
                Self::Add(_) | Self::Remove(_) | Self::Cover | Self::Uncover
            )
        }
    }

    /// A browser with two tab panes and a cover pane, all detached.
    struct TabRig {
        /// The directory the browser shows.
        _root: tempfile::TempDir,
        /// The browser.
        harness: Harness,
        /// The tab panes, then the cover pane.
        panes: [NodeId; 3],
    }

    impl TabRig {
        /// Build the rig.
        fn new() -> anyhow::Result<Self> {
            use canopy_widgets::Text;

            let (root, mut harness) = tab_site()?;
            let panes = harness.with_root_widget_context(|_: &mut FileSelect, context| {
                let mut pane = |text: &str| -> Result<NodeId> {
                    Ok(context.create_detached(Text::new(text))?.into())
                };
                Ok([pane("zero")?, pane("one")?, pane("cover")?])
            })?;
            Ok(Self {
                _root: root,
                harness,
                panes,
            })
        }

        /// Bring the browser back to its first state, then run `path`.
        fn replay(&mut self, path: &[TabOp]) -> anyhow::Result<()> {
            let panes = self.panes;
            self.harness
                .with_root_widget_context(|browser: &mut FileSelect, context| {
                    browser.faults.clear();
                    browser.uncover_view(context)?;
                    for pane in &panes[..2] {
                        browser.remove_tab(context, *pane)?;
                    }
                    if browser.split {
                        browser.toggle_split(context)?;
                    }
                    browser.select_named(context, "notes.txt".into())
                })?;
            for op in path {
                // An operation may be refused, such as a cover of a tab.
                let _ = self.apply(*op);
            }
            Ok(())
        }

        /// Apply `op` to the browser.
        fn apply(&mut self, op: TabOp) -> Result<()> {
            let panes = self.panes;
            self.harness
                .with_root_widget_context(|browser: &mut FileSelect, context| match op {
                    TabOp::Add(index) => browser.add_tab(
                        context,
                        panes[index],
                        format!("tab{index}"),
                        format!("tab{index}").into(),
                        PaneFooter::default(),
                        PaneKeys::View,
                    ),
                    TabOp::Remove(index) => browser.remove_tab(context, panes[index]).map(drop),
                    TabOp::Cover => {
                        let Some(path) = browser.selected_path().filter(|path| path.is_file())
                        else {
                            return Ok(());
                        };
                        browser.cover_view(
                            context,
                            panes[2],
                            path,
                            PaneFooter::default(),
                            PaneKeys::View,
                        )
                    }
                    TabOp::Uncover => browser.uncover_view(context).map(drop),
                    TabOp::Step => browser.cycle_tab(context, 1),
                    TabOp::Split => browser.toggle_split(context),
                    TabOp::Activate(index) => browser.select_tab(context, index),
                    TabOp::Mark(index) => {
                        let edited = browser.pane_edited(panes[index]);
                        browser.set_pane_edited(context, panes[index], !edited)
                    }
                    TabOp::Select => {
                        let file = browser.selected_path().is_some_and(|path| path.is_file());
                        let name = if file { "child" } else { "notes.txt" };
                        browser.select_named(context, name.into())
                    }
                })
        }

        /// Return what the records say, with each pane named by its index,
        /// after checking that the invariants hold.
        fn state(&mut self) -> anyhow::Result<String> {
            let panes = self.panes;
            Ok(self
                .harness
                .with_root_widget_context(|browser: &mut FileSelect, context| {
                    browser
                        .check_attached(context)
                        .map_err(canopy::error::Error::Invalid)?;
                    let name = |node: NodeId| {
                        panes
                            .iter()
                            .position(|pane| *pane == node)
                            .map_or_else(|| format!("{node:?}"), |index| index.to_string())
                    };
                    let tabs: Vec<String> = browser
                        .tab_panes()
                        .into_iter()
                        .map(|(node, _)| name(node))
                        .collect();
                    let cover = browser
                        .cover
                        .as_ref()
                        .map(|cover| (name(cover.pane.node), cover.left));
                    let edited: Vec<String> =
                        browser.edited.iter().map(|node| name(*node)).collect();
                    Ok(format!(
                        "tabs {tabs:?} active {} last {} split {} cover {cover:?} \
                             edited {edited:?} shows {:?} selected {:?}",
                        browser.tabs.active,
                        browser.tabs.last,
                        browser.split,
                        browser.current_pane().map(name),
                        browser.selected_path().and_then(|path| path
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())),
                    ))
                })?)
        }
    }

    #[test]
    fn every_tab_operation_keeps_the_invariants_and_a_failed_one_rolls_back() -> anyhow::Result<()>
    {
        use std::collections::{HashSet, VecDeque};

        const DEPTH: usize = 3;
        let mut rig = TabRig::new()?;
        let first = rig.state()?;
        rig.replay(&[])?;
        assert_eq!(rig.state()?, first, "a replay starts from the first state");
        let mut seen = HashSet::from([first]);
        let mut queue = VecDeque::from([Vec::<TabOp>::new()]);
        let mut failures = 0;
        while let Some(path) = queue.pop_front() {
            rig.replay(&path)?;
            let before = rig.state()?;
            for op in TabOp::ALL {
                // Fail each tree effect of the operation in turn: the browser
                // rolls back to the state before it.
                if op.fallible() {
                    for step in 0.. {
                        rig.harness.with_root_widget(|browser: &mut FileSelect| {
                            browser.faults.fail_after(step);
                        });
                        let failed = rig.apply(op).is_err();
                        let waiting = rig
                            .harness
                            .with_root_widget(|browser: &mut FileSelect| browser.faults.clear());
                        let after = rig.state()?;
                        if waiting {
                            // The operation ended before the failure: it ran
                            // in full, or was refused.
                            rig.replay(&path)?;
                            break;
                        }
                        assert!(failed, "{path:?} then {op:?}: an injected failure surfaces");
                        assert_eq!(
                            after, before,
                            "{path:?} then {op:?} failing at {step} rolls back"
                        );
                        failures += 1;
                    }
                }
                let _ = rig.apply(op);
                let after = rig.state()?;
                if path.len() < DEPTH && seen.insert(after) {
                    let mut next = path.clone();
                    next.push(op);
                    queue.push_back(next);
                }
                rig.replay(&path)?;
            }
        }
        assert!(seen.len() > 20, "the search reaches {} states", seen.len());
        assert!(failures > 0);
        Ok(())
    }
}
