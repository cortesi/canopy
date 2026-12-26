//! The view switcher: a menu of the views that apply to the selected entry,
//! which picks one for the session.
//!
//! The switcher is a stock [`Menu`], so it looks and works as every menu
//! does, and closes itself. Its rows are a choice, as in the options panel:
//! `(•)` marks the pick, or automatic, which names the view that the view
//! order gives. A request to open it while it closes is refused with a
//! warning.

use canopy::{
    Context, ScriptEnum, commands::CommandTarget, error::Result, input::Opened, runtime::NoticePost,
};
use canopy_widgets::{Menu, MenuItem, MenuRequest, MenuRow};

use crate::{FileSelect, views::View};

/// The mark of the choice that holds, and of one that does not.
const CHOSEN: (&str, &str) = ("(•)", "( )");

impl FileSelect {
    /// Return the switcher's rows, and the row of the choice that holds: the
    /// views that apply, in the view order, then automatic and next.
    fn switcher_items(&self, owner: CommandTarget) -> (Vec<MenuItem>, usize) {
        let mark = |chosen: bool| if chosen { CHOSEN.0 } else { CHOSEN.1 };
        let views = self.ordered_views();
        let mut items: Vec<MenuItem> = views
            .iter()
            .map(|view| {
                let row = MenuRow::new(view_key(*view), view.label().to_lowercase())
                    .with_value(mark(self.view_pick == Some(*view)));
                MenuItem::new(
                    row,
                    Self::call_pick_view(Some(view.name().to_owned())).with_target(owner),
                )
            })
            .collect();
        if views.is_empty() {
            items.push(MenuItem::note(
                MenuRow::new(None, "no view applies").with_muted(true),
            ));
        }
        let automatic = self
            .view_under(None)
            .map_or_else(String::new, |view| format!("{} ", view.name()));
        let chosen = self
            .view_pick
            .and_then(|pick| views.iter().position(|view| *view == pick))
            .unwrap_or(items.len());
        items.push(MenuItem::new(
            MenuRow::new(Some('a'), "automatic")
                .with_value(format!("{automatic}{}", mark(self.view_pick.is_none()))),
            Self::call_pick_view(None).with_target(owner),
        ));
        items.push(MenuItem::new(
            MenuRow::new(Some('v'), "next"),
            Self::call_next_view().with_target(owner),
        ));
        (items, chosen)
    }

    /// Open the view switcher over the view.
    pub(crate) fn open_switcher(&mut self, context: &mut dyn Context) -> Result<()> {
        let Some(switcher) = self.switcher else {
            return Ok(());
        };
        let root = context.node_id();
        let (items, chosen) = self.switcher_items(CommandTarget::Exact(root));
        let request = MenuRequest::new("view", items)
            .with_selected(chosen)
            .with_dim_target(root);
        let opened = self.switcher_session.open_with(context, (), |context| {
            Menu::open(context, switcher, root, request)
        })?;
        match opened {
            Opened::Now | Opened::Already => Ok(()),
            Opened::Closing => context.notify(NoticePost::warning("the view switcher is closing")),
        }
    }
}

/// Return the key that picks `view` in the switcher.
fn view_key(view: View) -> Option<char> {
    View::VARIANTS[view.index()].key
}

#[cfg(test)]
mod tests {
    use std::{collections::HashSet, fs};

    use canopy::ScriptEnum;
    use tempfile::tempdir;

    use super::view_key;
    use crate::{FileSelect, test_support::browser, views::View};

    #[test]
    fn the_switcher_reopens_after_an_outside_close_and_refuses_while_closing() -> anyhow::Result<()>
    {
        let root = tempdir()?;
        fs::write(root.path().join("notes.md"), "# notes\n")?;
        let mut harness = browser(root.path(), 80, 12)?;
        harness.render()?;
        let token = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.select_named(context, "notes.md".into())?;
            browser.view_switcher(context)?;
            Ok(browser.switcher_session.token(context))
        })?;
        let token = token.expect("the switcher opened");
        // A close by another route than the switcher's own.
        harness
            .with_root_widget_context(|_: &mut FileSelect, context| context.close_modal(token))?;
        harness.render()?;
        let reopened = harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.view_switcher(context)?;
            Ok(browser.switcher_session.token(context))
        })?;
        assert!(
            reopened.is_some_and(|reopened| reopened != token),
            "a new modal opens"
        );

        // A close and an open in one turn: the switcher is closing, so the
        // open is refused rather than stacking a second modal.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.switcher_session.close(context)?;
            browser.view_switcher(context)?;
            assert!(!browser.switcher_session.is_open(context));
            assert!(
                browser.switcher_session.token(context).is_some(),
                "still closing"
            );
            Ok(())
        })?;
        assert!(
            harness
                .canopy
                .notices()
                .iter()
                .any(|notice| notice.message == "the view switcher is closing")
        );
        harness.render()?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.view_switcher(context)?;
            assert!(
                browser.switcher_session.is_open(context),
                "it opens once closed"
            );
            Ok(())
        })?;
        Ok(())
    }

    /// The switcher's own keys, which no view may take: automatic and next,
    /// and the menu's navigation keys.
    const SWITCHER_KEYS: [char; 4] = ['a', 'v', 'j', 'k'];

    #[test]
    fn every_view_has_a_key_of_its_own() {
        let mut keys = HashSet::new();
        for view in View::ALL {
            let key = view_key(*view).expect("every view has a key");
            assert!(!SWITCHER_KEYS.contains(&key), "{key} is the switcher's");
            assert!(keys.insert(key), "{key} picks two views");
        }
    }
}
