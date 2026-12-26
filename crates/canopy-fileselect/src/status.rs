//! The status the browser shows in its footer line.
//!
//! The start of the line holds the host's items and the browser's own state,
//! such as a find's progress. The end holds what the view shows: the kind of
//! document, the view that shows it, its line and word counts, when it last
//! changed, and any notice about how it loaded. What the view shows keeps its
//! place over the host's items, which give compact forms of their own. A pane
//! that the host attached adds its own items, and a tab's pane replaces the
//! view's items, because the tab hides the view.

use std::time::SystemTime;

use canopy::{
    ViewContext,
    commands::ScriptEnum,
    status::StatusItem,
    text::{Span, SpanLine},
};
use canopy_widgets::format::AgeFormat;

use crate::{FileSelect, entry::TextCounts, view_pane::ViewPane};

/// A notice about how the view loaded keeps its place longest.
const NOTICE: i32 = 60;
/// The browser's own state, such as a find's progress.
const STATE: i32 = 50;
/// That the view is loading what it shows.
const LOADING: i32 = 46;
/// The kind of document the view shows.
const KIND: i32 = 45;
/// The view that shows, where the entry has more than one.
const VIEW: i32 = 42;
/// The view's line and word counts.
const COUNTS: i32 = 40;
/// When the viewed file last changed.
const MODIFIED: i32 = 10;

impl FileSelect {
    /// Return the browser's status items, for its footer line.
    pub(crate) fn status_items(&self, context: &dyn ViewContext) -> Vec<StatusItem> {
        // While the tabs column of split mode has the keys, its tab describes
        // itself, as a tab in the view's place does.
        let tabs_keys = self.tabs_have_keys(context);
        let attached = if tabs_keys {
            self.tabs_pane()
        } else {
            self.shown_attached()
        };
        let pane =
            attached.map(|attached| (&attached.footer, context.is_on_focus_path(attached.node)));
        let mut items = Vec::new();
        // The view alone hides the host's items.
        if !self.view_only() {
            items.extend(self.footer.iter().cloned());
        }
        let state = self.status_text(pane);
        let state = state.trim_start();
        if !state.is_empty() {
            items.push(
                StatusItem::new("state")
                    .priority(STATE)
                    .span("text", state.to_owned()),
            );
        }
        // A tab hides the view, so the tab's pane describes itself in place
        // of the view's items.
        if !self.tab_shows() && !tabs_keys && self.shown_cover().is_none() {
            items.extend(self.view_items(context));
        }
        if let Some(attached) = attached {
            // A pane that is gone has nothing to say.
            items.extend(context.status_of(attached.node).unwrap_or_default());
        }
        items
    }

    /// Return the items that describe what the view shows, at the end of the
    /// line. A view of anything but a file, such as a directory or a provided
    /// diff, has at most its name. A Markdown reader adds its own items, such
    /// as a partial render or the outcome of a copy, after the kind, and a
    /// table the cell it selects.
    fn view_items(&self, context: &dyn ViewContext) -> Vec<StatusItem> {
        let view = self.view_label().map(|view| {
            StatusItem::new("view")
                .at_end()
                .priority(VIEW)
                .span("kind", format!("{view} "))
        });
        let Some(watch) = &self.view_watch else {
            return view.into_iter().collect();
        };
        let mut items = Vec::new();
        if let Some(notice) = &self.view_notice {
            let notice = notice.clone();
            items.push(
                StatusItem::new("notice")
                    .at_end()
                    .priority(NOTICE)
                    .span("warning", notice),
            );
        }
        if self.images.loading() {
            items.push(
                StatusItem::new("loading")
                    .at_end()
                    .priority(LOADING)
                    .span("kind", "loading "),
            );
        }
        if let Some((style, kind)) = self.view_kind() {
            items.push(
                StatusItem::new("kind")
                    .at_end()
                    .priority(KIND)
                    .span(style, format!(" {kind} ")),
            );
        }
        items.extend(view);
        if let Ok(nodes) = self.nodes() {
            let pane_node = match self.view_pane {
                ViewPane::Markdown => Some(nodes.markdown),
                ViewPane::Table => Some(nodes.table),
                ViewPane::Animated => Some(nodes.animated),
                ViewPane::Paged => Some(nodes.paged),
                ViewPane::Strip => Some(nodes.strip),
                ViewPane::Text | ViewPane::Listing | ViewPane::Image | ViewPane::Attached => None,
            };
            if let Some(node) = pane_node {
                items.extend(context.status_of(node).unwrap_or_default());
            }
        }
        if let Some(counts) = self.view_counts {
            items.push(counts_item(counts));
        }
        if let Some(changed) = watch.changed() {
            // A stamp in the future reads as no age.
            let elapsed = SystemTime::now()
                .duration_since(changed)
                .unwrap_or_default();
            let age = AgeFormat::COMPACT.format(elapsed);
            let full = format!(
                "modified {}",
                AgeFormat::COMPACT.with_suffix(" ago").format(elapsed)
            );
            items.push(
                StatusItem::new("modified")
                    .at_end()
                    .priority(MODIFIED)
                    .span("modified", full)
                    .compact(Span::new("modified", age)),
            );
        }
        items
    }

    /// Return the name of the view that shows, marked when the user picked
    /// it, where the entry has more than one view or a pick holds.
    fn view_label(&self) -> Option<String> {
        let shown = self.view_shown?;
        let picked = self.view_pick == Some(shown);
        if !picked && self.ordered_views().len() < 2 {
            return None;
        }
        let name = shown.name();
        Some(if picked {
            format!("{name} (picked)")
        } else {
            name.to_owned()
        })
    }

    /// Return the style and label of the kind of document the view shows.
    fn view_kind(&self) -> Option<(&'static str, String)> {
        match self.view_pane {
            ViewPane::Markdown => match self.view_preview_label {
                Some(label) => Some(("kind", label.to_owned())),
                None => Some(("kind/markdown", "markdown".to_owned())),
            },
            ViewPane::Table => Some(("kind", "table".to_owned())),
            ViewPane::Image => Some((
                "kind",
                self.view_preview_label.unwrap_or("image").to_owned(),
            )),
            ViewPane::Animated => {
                Some(("kind", self.view_preview_label.unwrap_or("gif").to_owned()))
            }
            ViewPane::Paged => Some((
                "kind",
                self.view_preview_label.unwrap_or("paged").to_owned(),
            )),
            ViewPane::Strip => Some((
                "kind",
                self.view_preview_label.unwrap_or("strip").to_owned(),
            )),
            ViewPane::Text if !self.view_syntax.is_empty() => {
                Some(("kind", self.view_syntax.to_lowercase()))
            }
            ViewPane::Text | ViewPane::Listing | ViewPane::Attached => None,
        }
    }
}

/// Return the item for a view's line and word counts. Each value reads apart
/// from its unit, and a compact form keeps the numbers.
fn counts_item(counts: TextCounts) -> StatusItem {
    let unit = |count: usize, one: &str, many: &str| if count == 1 { one } else { many }.to_owned();
    let mut item = StatusItem::new("counts")
        .at_end()
        .priority(COUNTS)
        .span("value", counts.lines.to_string())
        .span("unit", unit(counts.lines, " line", " lines"))
        .span("label", " · ")
        .span("value", counts.words.to_string())
        .span("unit", unit(counts.words, " word", " words"));
    let mut compact = SpanLine::from([
        Span::new("value", counts.lines.to_string()),
        Span::new("unit", "L "),
        Span::new("value", counts.words.to_string()),
        Span::new("unit", "W"),
    ]);
    if counts.partial {
        item = item.span("warning", " (partial)");
        compact.push("warning", " (partial)");
    }
    item.compact(compact)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use crate::{
        FileSelect,
        test_support::{browser, footer},
    };

    #[test]
    fn the_footer_names_a_picked_view_of_a_directory() -> anyhow::Result<()> {
        let root = tempdir()?;
        fs::create_dir(root.path().join("directory"))?;
        let mut harness = browser(root.path(), 80, 20)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.pick_view(context, Some("pretty".into()))
        })?;
        harness.render()?;
        let line = footer(&harness);
        assert!(line.contains("pretty (picked)"), "{line:?}");
        Ok(())
    }
}
