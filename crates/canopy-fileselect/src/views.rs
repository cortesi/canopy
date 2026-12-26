//! The ways the view can show an entry, and the rule that picks one.
//!
//! Each view says whether it applies to the selected entry. The view order,
//! an option, ranks every view, and the first one that applies shows. A
//! session pick puts one view ahead of the order for a while.

use canopy::{Context, error::Result};
use canopy_options::{OptionEnum, Order};
use canopy_widgets::is_svg_path;

use crate::{
    FileSelect,
    entry::Entry,
    preview::{PreviewMeta, PreviewRegistry},
    tables,
    view_pane::viewable_image,
};

/// One way to show an entry, in the default order.
#[derive(OptionEnum, Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum View {
    /// A comparison that the host provides, such as a diff.
    #[option(key = 'd')]
    Diff,
    /// The comparisons of every entry of the listing, one after the other,
    /// which the host provides, such as the diffs of a change set. Its pane
    /// spans the listing, as [`FileSelect::span_view`] says.
    #[option(key = 'c')]
    Changes,
    /// The entry's own viewer: rendered Markdown, a table, an image, or a
    /// directory's entries.
    #[option(key = 'p')]
    Pretty,
    /// The entry's text.
    #[option(key = 'r')]
    Raw,
}

/// What the selected entry is, as the built-in views see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Subject {
    /// Nothing is selected.
    Nothing,
    /// A directory, which shows its entries.
    Directory,
    /// An image.
    Image,
    /// An SVG drawing, which renders as an image and has text.
    Drawing,
    /// A file handled by a registered [`crate::PreviewHandler`] (PDF, video,
    /// etc.).
    Preview(PreviewMeta),
    /// A whole Markdown document, which renders and has text.
    Markdown,
    /// A delimited file, such as CSV, that reads as a table and has text.
    Table,
    /// Any other file, which shows as text.
    File,
    /// Text the host supplied for a listing row.
    VirtualText,
}

impl Subject {
    /// Return what `entry` is, from its path alone, before a read: a
    /// Markdown file may turn out partial, and a delimited file may not
    /// parse, and then they have no pretty view.
    pub(crate) fn guess(entry: Option<&Entry>, previews: &PreviewRegistry) -> Self {
        match entry {
            None => Self::Nothing,
            Some(entry) if entry.leads_to_directory() => Self::Directory,
            Some(entry) if let Some(resolved) = previews.resolve(&entry.path) => {
                Self::Preview(resolved.meta)
            }
            Some(entry) if viewable_image(&entry.path) && is_svg_path(&entry.path) => Self::Drawing,
            Some(entry) if viewable_image(&entry.path) => Self::Image,
            Some(entry) if canopy_xmark::is_markdown(&entry.path) => Self::Markdown,
            Some(entry) if tables::delimiter(&entry.path).is_some() => Self::Table,
            Some(_) => Self::File,
        }
    }

    /// Return whether the views that the host provides, such as a diff,
    /// apply to the subject: a file, or the host's text row, which stands
    /// for the listing's files as a whole.
    pub(crate) const fn takes_provided(self) -> bool {
        matches!(
            self,
            Self::Image
                | Self::Drawing
                | Self::Preview(_)
                | Self::Markdown
                | Self::Table
                | Self::File
                | Self::VirtualText
        )
    }
}

/// Return the built-in views that apply to `subject`, in their declared
/// order.
pub(crate) fn built_in(subject: Subject) -> &'static [View] {
    match subject {
        Subject::Nothing => &[],
        Subject::Preview(meta) if meta.has_raw => &[View::Pretty, View::Raw],
        Subject::Directory | Subject::Image | Subject::Preview(_) => &[View::Pretty],
        Subject::Drawing | Subject::Markdown | Subject::Table => &[View::Pretty, View::Raw],
        Subject::File | Subject::VirtualText => &[View::Raw],
    }
}

/// Return the views of `applicable` in `order`.
fn ordered(applicable: &[View], order: &Order<View>) -> Vec<View> {
    order
        .iter()
        .filter(|view| applicable.contains(view))
        .collect()
}

/// Return the view that shows: the session pick if it applies, and else the
/// first view of `views`. With no view that applies, none shows, and the
/// view shows its message.
fn shown(views: &[View], pick: Option<View>) -> Option<View> {
    pick.filter(|view| views.contains(view))
        .or_else(|| views.first().copied())
}

impl FileSelect {
    /// Return the views that apply to the selected entry, in the effective
    /// view order.
    pub(crate) fn ordered_views(&self) -> Vec<View> {
        ordered(&self.applicable_views(), self.effective_view_order())
    }

    /// Return the view that the selected entry's views, the pick, and the
    /// order choose.
    pub(crate) fn chosen_view(&self) -> Option<View> {
        self.view_under(self.view_pick)
    }

    /// Return the view that the selected entry shows under `pick`.
    ///
    /// The host's text row shows a provided view only where that view spans
    /// the listing, since its pane then holds the row's text among the
    /// files. Under a provided view of one file, the row shows its own text.
    /// An image shows itself under a provided view of one file that yields
    /// to images, unless the user picked that view.
    pub(crate) fn view_under(&self, pick: Option<View>) -> Option<View> {
        let view = shown(&self.ordered_views(), pick)?;
        let Some(provided) = self
            .provided
            .get(&view)
            .filter(|provided| provided.span.is_none())
        else {
            return Some(view);
        };
        let own = match self.view_subject {
            Subject::VirtualText => true,
            Subject::Image | Subject::Preview(_) => provided.yields_to_images && pick != Some(view),
            _ => false,
        };
        if own {
            return built_in(self.view_subject).first().copied();
        }
        Some(view)
    }

    /// Choose the view that shows.
    pub(crate) fn choose_view(&mut self) {
        self.view_shown = self.chosen_view();
    }

    /// Return whether the view that shows is one that the host provides.
    pub(crate) fn shows_provided(&self) -> bool {
        self.view_shown
            .is_some_and(|view| self.provided.contains_key(&view))
    }

    /// Set the session pick, and show the view it gives.
    pub(crate) fn set_view_pick(
        &mut self,
        context: &mut dyn Context,
        pick: Option<View>,
    ) -> Result<()> {
        self.view_pick = pick;
        self.sync_views(context)
    }

    /// Pick the view after the one that holds, among those that apply, and
    /// wrap. With one view that applies, nothing changes.
    ///
    /// The view that holds is the pick where it applies, and else the view
    /// that shows. The two differ only on the host's text row, which shows
    /// its own text under a view of one file, so the steps go on from the
    /// pick there.
    pub(crate) fn step_view(&mut self, context: &mut dyn Context) -> Result<()> {
        let views = self.ordered_views();
        if views.len() < 2 {
            return Ok(());
        }
        let next = self
            .view_pick
            .filter(|pick| views.contains(pick))
            .or(self.view_shown)
            .and_then(|held| views.iter().position(|view| *view == held))
            .map_or(0, |index| (index + 1) % views.len());
        self.set_view_pick(context, Some(views[next]))
    }
}

#[cfg(test)]
mod tests {
    use canopy_options::Order;

    use super::{Subject, View, built_in, ordered, shown};

    /// Return an order that starts with `first`.
    fn order(first: &[View]) -> Order<View> {
        first.iter().copied().collect()
    }

    /// Choose the view from `applicable` under `pick` and `order`.
    fn choose(applicable: &[View], pick: Option<View>, order: &Order<View>) -> Option<View> {
        shown(&ordered(applicable, order), pick)
    }

    #[test]
    fn the_first_view_of_the_order_that_applies_shows() {
        let applicable = built_in(Subject::Markdown);
        assert_eq!(
            choose(applicable, None, &Order::default()),
            Some(View::Pretty),
            "diff leads the order, but applies only where a host gives it"
        );
        assert_eq!(
            choose(applicable, None, &order(&[View::Raw])),
            Some(View::Raw)
        );
        assert_eq!(
            choose(built_in(Subject::Image), None, &order(&[View::Raw])),
            Some(View::Pretty),
            "raw never applies to an image"
        );
        assert_eq!(
            choose(&[View::Diff, View::Raw], None, &Order::default()),
            Some(View::Diff)
        );
    }

    #[test]
    fn a_pick_shows_where_it_applies() {
        let applicable = built_in(Subject::Markdown);
        assert_eq!(
            choose(applicable, Some(View::Raw), &Order::default()),
            Some(View::Raw)
        );
        assert_eq!(
            choose(
                built_in(Subject::Directory),
                Some(View::Raw),
                &Order::default()
            ),
            Some(View::Pretty),
            "elsewhere the order decides"
        );
    }

    #[test]
    fn nothing_shows_where_no_view_applies() {
        assert_eq!(built_in(Subject::Nothing), &[]);
        assert_eq!(choose(&[], Some(View::Raw), &Order::default()), None);
        assert_eq!(built_in(Subject::File), &[View::Raw]);
    }
}
