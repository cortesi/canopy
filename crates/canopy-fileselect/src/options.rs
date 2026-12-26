//! The browser's options: their declaration, and how the browser applies
//! them.
//!
//! The browser keeps the values it shows in its own fields. A store holds
//! the options, and the browser applies a change of the store to its fields.
//! Some modes show a value of their own for a time, such as the alphabetical
//! order of flat style. Such a value is an overlay on the field, and the
//! option keeps its value.

use canopy::{Context, error::Result};
use canopy_options::{Follower, OptionEnum, OptionGroup, OptionsHandle, Set};
use canopy_widgets::editor::{LineNumbers, WrapMode};

use crate::{
    FileSelect,
    column_metadata::{Column, ColumnSet},
    entry::{Order, SortDirection, next_random_seed},
    view::{PaneLayout, WidthPolicy},
    views::View,
};

/// The options of a file browser.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
pub struct FileSelectOptions {
    /// Which entries the listings show, and how they sort them.
    pub files: ListingSettings,
    /// How many listing columns show, and how wide they are.
    pub columns: ColumnSettings,
    /// How the view shows the selected entry.
    pub view: ViewSettings,
}

/// How the listings show and sort their entries.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
pub struct ListingSettings {
    /// Show entries whose names start with a dot.
    #[option(key = '.', label = "hidden files")]
    pub hidden: bool,
    /// Hide the entries that Git ignores: those that the `.gitignore` files,
    /// the repository's `info/exclude`, or the global excludes name. The
    /// listing of a directory that Git ignores still shows its own entries.
    pub gitignore: bool,
    /// How the current listing sorts its entries. Size, modified, and created
    /// orders show the metadata column they read while they sort.
    pub order: Order,
    /// Whether the order sorts low to high or high to low.
    #[option(key = 'r')]
    pub direction: SortDirection,
    /// The metadata columns beside each entry of the current listing.
    pub metadata: Set<Column>,
}

/// How many listing columns show, and how wide they are.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
pub struct ColumnSettings {
    /// Which listings share the row with the view.
    pub layout: PaneLayout,
    /// Whether the listings fit their entries or share the row equally.
    pub widths: WidthPolicy,
    /// Show the persistent tabs, such as terminals and editors, in a column
    /// of their own, right of the view.
    #[option(label = "split tabs")]
    pub split: bool,
}

/// Number of thumbnail frames extracted for video contact-sheet previews.
#[derive(OptionEnum, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum VideoFrames {
    /// Automatically fill the preview pane with a balanced complete grid.
    #[default]
    #[option(label = "auto")]
    Auto,
    /// Four equidistant thumbnails (2×2).
    #[option(label = "4")]
    Four,
    /// Six equidistant thumbnails (3×2).
    #[option(label = "6")]
    Six,
    /// Nine equidistant thumbnails (3×3).
    #[option(label = "9")]
    Nine,
    /// Twelve equidistant thumbnails (4×3).
    #[option(label = "12")]
    Twelve,
    /// Sixteen equidistant thumbnails (4×4).
    #[option(label = "16")]
    Sixteen,
}

impl VideoFrames {
    /// Return the fixed frame count, or `0` for [`Self::Auto`].
    #[must_use]
    pub const fn count(self) -> usize {
        match self {
            Self::Auto => 0,
            Self::Four => 4,
            Self::Six => 6,
            Self::Nine => 9,
            Self::Twelve => 12,
            Self::Sixteen => 16,
        }
    }
}

/// How the view shows the selected entry.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "view option group declares independent boolean user settings"
)]
pub struct ViewSettings {
    /// Wrap long lines of text and of Markdown Source.
    #[option(label = "wrap lines", default = true)]
    pub wrap: bool,
    /// Number the lines of text and of Markdown Source.
    pub line_numbers: bool,
    /// The ways to show an entry, most wanted first. The first one that
    /// applies to the selected entry shows.
    pub order: canopy_options::Order<View>,
    /// Show the view's content as a column in the middle of the pane.
    pub centered: bool,
    /// Number of equidistant screenshots extracted for video previews.
    #[option(label = "video frames")]
    pub video_frames: VideoFrames,
    /// Automatically play animated GIF and WebP images in the preview pane.
    #[option(label = "animate images", default = true)]
    pub animate_images: bool,
}

/// Return the column set of a metadata option.
pub(crate) fn column_set(metadata: &Set<Column>) -> ColumnSet {
    let mut columns = ColumnSet::default();
    for column in metadata.iter() {
        columns.set(column, true);
    }
    columns
}

impl FileSelect {
    /// Take the options of `handle`, in place of the browser's own store.
    ///
    /// The browser shows the values of the options from the start.
    pub fn with_options(mut self, handle: OptionsHandle<FileSelectOptions>) -> Result<Self> {
        self.options = Follower::new(handle);
        self.adopt_options();
        if self.fixed_file.is_none() {
            self.reload(None)?;
        }
        Ok(self)
    }

    /// Return the browser options currently applied.
    #[must_use]
    pub fn applied_options(&self) -> &FileSelectOptions {
        self.options.applied()
    }

    /// Set the browser's fields from the options, before it mounts.
    fn adopt_options(&mut self) {
        let options = self.options.applied().clone();
        self.view.dotfiles = options.files.hidden;
        self.view.gitignore = options.files.gitignore;
        self.view.order = options.files.order;
        self.view.direction = options.files.direction;
        self.view.columns = self.shown_columns(&options.files);
        if self.fixed_file.is_none() {
            self.pane_layout = options.columns.layout;
        }
        self.sizing = options.columns.widths;
        self.split = options.columns.split;
        self.source_wrap = wrap_mode(options.view.wrap);
        self.line_numbers = line_numbers(options.view.line_numbers);
        self.view_order = options.view.order.clone();
        self.centered = options.view.centered;
        self.video_frames = options.view.video_frames.count();
        self.animate_images = options.view.animate_images;
    }

    /// Hear the store's changes once the browser mounts.
    pub(crate) fn subscribe_options(&self, context: &mut dyn Context) -> Result<()> {
        self.options.follow(context, Self::apply_options)
    }

    /// Write the options with `write`, then apply the change.
    pub(crate) fn write_options(
        &mut self,
        context: &mut dyn Context,
        write: impl FnOnce(&mut FileSelectOptions) + 'static,
    ) -> Result<()> {
        self.options.write(context, write)?;
        self.apply_options(context)
    }

    /// Revert the live values of the listing options, then apply the change.
    pub(crate) fn revert_listing_options(&mut self, context: &mut dyn Context) -> Result<()> {
        self.options.revert(context, "files")?;
        self.apply_options(context)
    }

    /// Return whether the listing options have live values.
    pub(crate) fn listing_options_live(&self) -> bool {
        self.options.live_at("files")
    }

    /// Return whether the listing shows something other than its options,
    /// such as the order of flat style.
    pub(crate) fn listing_overlaid(&self) -> bool {
        let listing = &self.options.applied().files;
        let columns = self.shown_columns(listing);
        self.view.order != listing.order
            || self.view.direction != listing.direction
            || self.view.dotfiles != listing.hidden
            || self.view.gitignore != listing.gitignore
            || self.view.columns != columns
    }

    /// Show the listing options again, dropping any overlay.
    pub(crate) fn restore_listing_options(&mut self, context: &mut dyn Context) -> Result<()> {
        let listing = self.options.applied().files.clone();
        self.show_listing(context, None, &listing)
    }

    /// Apply the options that changed since the browser applied them last.
    fn apply_options(&mut self, context: &mut dyn Context) -> Result<()> {
        let Some((previous, next)) = self.options.take_change() else {
            return Ok(());
        };
        if self.fixed_file.is_none() {
            if previous.files != next.files {
                self.show_listing(context, Some(&previous.files), &next.files)?;
            }
            if previous.columns.widths != next.columns.widths {
                self.sizing = next.columns.widths;
                self.apply_sizing(context)?;
            }
            if previous.columns.split != next.columns.split {
                self.show_split(context, next.columns.split)?;
            }
            if previous.columns.layout != next.columns.layout {
                let layout = self.effective_layout();
                self.show_layout(context, layout)?;
            }
        }
        let view = &next.view;
        if previous.view.wrap != view.wrap || previous.view.line_numbers != view.line_numbers {
            self.source_wrap = wrap_mode(view.wrap);
            self.line_numbers = line_numbers(view.line_numbers);
            self.apply_source_options(context)?;
        }
        if previous.view.order != view.order {
            self.view_order = view.order.clone();
            // The view shows again only when the order changes which view
            // that is.
            self.sync_views(context)?;
        }
        if previous.view.centered != view.centered {
            self.centered = view.centered;
            self.sync_centered(context)?;
        }
        if previous.view.video_frames != view.video_frames {
            self.set_video_frames(context, view.video_frames)?;
        }
        if previous.view.animate_images != view.animate_images {
            self.animate_images = view.animate_images;
            if let Ok(nodes) = self.nodes() {
                let autoplay = self.animate_images;
                context.with_widget_mut(
                    nodes.animated,
                    |pane: &mut crate::animated_pane::AnimatedImagePane, ctx| {
                        pane.set_autoplay(ctx, autoplay)
                    },
                )?;
            }
        }
        Ok(())
    }

    /// Show the listing options `listing`, with the git column of the
    /// changes filter, and read the listing again.
    ///
    /// When the order and direction stay those of `previous`, an overlay of
    /// them, such as flat style's alphabetical order, stays too.
    fn show_listing(
        &mut self,
        context: &mut dyn Context,
        previous: Option<&ListingSettings>,
        listing: &ListingSettings,
    ) -> Result<()> {
        let had_detail = self.view.options().metadata;
        let had_filter = self.view.walk_filter();
        let ordered = previous.is_none_or(|previous| {
            previous.order != listing.order || previous.direction != listing.direction
        });
        if ordered {
            if listing.order == Order::Random
                && previous.is_none_or(|previous| previous.order != Order::Random)
            {
                self.view.random_seed = next_random_seed();
            }
            self.view.order = listing.order;
            self.view.direction = listing.direction;
        }
        self.view.dotfiles = listing.hidden;
        if previous.is_none_or(|previous| previous.gitignore != listing.gitignore) {
            self.view.gitignore = listing.gitignore;
        }
        self.view.columns = self.shown_columns(listing);
        self.reload_active(context)?;
        // A find walked with the old filter, so its results and a cached
        // fuzzy walk are stale.
        if self.view.walk_filter() != had_filter {
            return self.rerun_find(context);
        }
        // A find read its results without the metadata a new column needs.
        if self.view.options().metadata > had_detail
            && let Some(pattern) = self.find.as_ref().map(|find| find.query().to_owned())
        {
            return self.restart_find(context, pattern);
        }
        Ok(())
    }

    /// Return the columns that `listing` shows: its metadata columns, the
    /// column the shown order reads, and the git column of the changes
    /// filter.
    pub(crate) fn shown_columns(&self, listing: &ListingSettings) -> ColumnSet {
        let mut columns = column_set(&listing.metadata);
        if let Some(column) = self.view.order.column() {
            columns.set(column, true);
        }
        if self.view.changes_only {
            columns.set(Column::Git, true);
        }
        columns
    }

    /// Return the direction that naming `order` gives: a new order sorts
    /// low to high, and the shown metadata order flips.
    pub(crate) fn direction_of(&self, order: Order) -> SortDirection {
        if order == self.view.order && order.column().is_some() {
            self.view.direction.flipped()
        } else {
            SortDirection::Ascending
        }
    }
}

/// Return the wrap mode of the `wrap` option.
const fn wrap_mode(wrap: bool) -> WrapMode {
    if wrap { WrapMode::Soft } else { WrapMode::None }
}

/// Return the line numbers of the `line_numbers` option.
const fn line_numbers(shown: bool) -> LineNumbers {
    if shown {
        LineNumbers::Absolute
    } else {
        LineNumbers::None
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, time::Duration};

    use canopy::testing::harness::Harness;
    use canopy_options::{OptionGroup, Schema, Store, Value};

    use super::*;
    use crate::{
        FindProgress,
        test_support::{TestDir, test_dir},
    };

    /// A browser over `names`, with the options of `store`.
    fn browser(
        names: &[&str],
        store: &Store<FileSelectOptions>,
    ) -> anyhow::Result<(TestDir, Harness)> {
        let root = test_dir()?;
        for name in names {
            fs::write(root.path().join(name), "x")?;
        }
        let browser = FileSelect::new(root.path())?.with_options(store.handle())?;
        let mut harness = Harness::builder(browser)
            .register::<FileSelect>()
            .size(80, 12)
            .build()?;
        harness.render()?;
        Ok((root, harness))
    }

    /// Return the names of the current listing.
    fn names(harness: &mut Harness) -> Vec<String> {
        harness.with_root_widget(|browser: &mut FileSelect| {
            browser
                .directory
                .entries
                .iter()
                .map(|entry| entry.name.clone())
                .collect()
        })
    }

    #[test]
    fn a_change_from_the_store_reaches_the_browser() -> anyhow::Result<()> {
        let store = Store::<FileSelectOptions>::default();
        let (_root, mut harness) = browser(&[".secret", "shown.txt"], &store)?;
        assert_eq!(names(&mut harness), ["shown.txt"]);
        let handle = store.handle();
        harness.canopy.with_root_context(|context| {
            handle.update(context, |options| options.files.hidden = true)
        })?;
        assert_eq!(names(&mut harness), [".secret", "shown.txt"]);

        // A change while the browser is busy, here with a host's call, waits
        // for the call to complete.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            handle.update(context, |options| options.columns.layout = PaneLayout::Two)?;
            assert_eq!(browser.panes(), 3, "the busy browser applies nothing yet");
            Ok(())
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.panes()),
            2,
            "the change applies as the call completes, without a poll"
        );
        Ok(())
    }

    #[test]
    fn leaving_flat_style_restores_the_latest_options_and_so_does_an_unmount() -> anyhow::Result<()>
    {
        use canopy::Widget as _;

        use crate::{Order, PaneLayout};

        let store = Store::<FileSelectOptions>::default();
        let (_root, mut harness) = browser(&["a.txt"], &store)?;
        let handle = store.handle();
        let state = |harness: &mut Harness| {
            harness.with_root_widget(|browser: &mut FileSelect| {
                (browser.view.order, browser.pane_layout)
            })
        };
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, true)
        })?;
        assert_eq!(
            state(&mut harness).0,
            Order::Alphabetic,
            "flat style's overlay"
        );
        // An option that changes during flat style shows once it ends.
        harness.canopy.with_root_context(|context| {
            handle.update(context, |options| options.columns.layout = PaneLayout::Two)
        })?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, false)
        })?;
        assert_eq!(state(&mut harness), (Order::Natural, PaneLayout::Two));

        harness.canopy.with_root_context(|context| {
            handle.update(context, |options| {
                options.columns.layout = PaneLayout::Three;
            })
        })?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, true)
        })?;
        assert_eq!(state(&mut harness), (Order::Alphabetic, PaneLayout::Two));
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.on_unmount(context);
            Ok(())
        })?;
        assert_eq!(
            state(&mut harness),
            (Order::Natural, PaneLayout::Three),
            "an unmount leaves no overlay"
        );
        Ok(())
    }

    #[test]
    fn the_gitignore_option_hides_what_git_ignores() -> anyhow::Result<()> {
        let store = Store::<FileSelectOptions>::default();
        let (root, mut harness) = browser(&["a.log", "b.txt"], &store)?;
        fs::create_dir(root.path().join(".git"))?;
        fs::write(root.path().join(".gitignore"), "*.log\n")?;
        let handle = store.handle();
        for (gitignore, shown) in [(true, &["b.txt"][..]), (false, &["a.log", "b.txt"])] {
            harness.canopy.with_root_context(|context| {
                handle.update(context, move |options| {
                    options.files.gitignore = gitignore;
                })
            })?;
            assert_eq!(names(&mut harness), shown, "gitignore {gitignore}");
        }
        Ok(())
    }

    #[test]
    fn a_filter_change_runs_the_open_find_again() -> anyhow::Result<()> {
        let store = Store::<FileSelectOptions>::default();
        let (root, mut harness) = browser(&["shown.txt", ".secret.txt", "a.log"], &store)?;
        fs::create_dir(root.path().join(".git"))?;
        fs::write(root.path().join(".gitignore"), "*.log\n")?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.start_fuzzy(context)?;
            browser.set_find_fuzzy(context, "txt".into())
        })?;
        assert_eq!(found(&mut harness)?, ["shown.txt"]);

        let handle = store.handle();
        harness.canopy.with_root_context(|context| {
            handle.update(context, |options| options.files.hidden = true)
        })?;
        assert_eq!(found(&mut harness)?, [".secret.txt", "shown.txt"]);

        // The gitignore option starts off, so the search walks what Git
        // ignores until the option hides it.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_find_fuzzy(context, "log".into())
        })?;
        assert_eq!(found(&mut harness)?, ["a.log"]);
        harness.canopy.with_root_context(|context| {
            handle.update(context, |options| options.files.gitignore = true)
        })?;
        assert_eq!(found(&mut harness)?, Vec::<String>::new());
        Ok(())
    }

    /// Wait for the open find to complete, and return its sorted names.
    fn found(harness: &mut Harness) -> anyhow::Result<Vec<String>> {
        harness.wait_until(Duration::from_secs(5), |harness| {
            Ok(harness.with_root_widget(|browser: &mut FileSelect| {
                browser.find_state() == FindProgress::Complete
            }))
        })?;
        let mut names = harness.with_root_widget(|browser: &mut FileSelect| {
            browser.find.as_ref().map_or_else(Vec::new, |find| {
                find.listing
                    .entries
                    .iter()
                    .map(|entry| entry.name.clone())
                    .collect()
            })
        });
        names.sort();
        Ok(names)
    }

    #[test]
    fn options_set_before_mount_show_from_the_start() -> anyhow::Result<()> {
        let store = Store::<FileSelectOptions>::default();
        let handle = store.handle();
        let mut harness = Harness::new(Blank)?;
        harness.with_root_widget_context(|_: &mut Blank, context| {
            handle.update(context, |options| {
                options.files.hidden = true;
                options.files.order = Order::Size;
            })
        })?;
        drop(harness);
        let (_root, mut harness) = browser(&[".secret", "shown.txt"], &store)?;
        assert_eq!(names(&mut harness), [".secret", "shown.txt"]);
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.columns()),
            "size",
            "the order shows its column"
        );
        assert!(
            harness.tbuf().contains_text("sz ↑"),
            "the listing draws the column it sorts by"
        );
        Ok(())
    }

    #[test]
    fn a_two_column_layout_before_mount_hides_the_parent() -> anyhow::Result<()> {
        let store = Store::<FileSelectOptions>::default();
        let mut setup = Harness::new(Blank)?;
        setup.with_root_widget_context(|_: &mut Blank, context| {
            store
                .handle()
                .update(context, |options| options.columns.layout = PaneLayout::Two)
        })?;
        drop(setup);
        let (_root, mut harness) = browser(&["a.txt"], &store)?;
        let parent = harness
            .with_root_widget(|browser: &mut FileSelect| browser.nodes().expect("mounted").parent);
        let width = harness
            .canopy
            .with_root_view(|view| view.view_of(parent).map_or(0, |view| view.outer.w));
        assert_eq!(width, 0, "the parent listing is hidden from the start");
        Ok(())
    }

    #[test]
    fn the_layout_offers_one_two_and_three_columns() {
        let schema = Schema::of::<FileSelectOptions>();
        let keys: Vec<Option<char>> = schema
            .leaf("columns.layout")
            .expect("the layout is an option")
            .kind
            .variants()
            .iter()
            .map(|variant| variant.key)
            .collect();
        assert_eq!(keys, [Some('1'), Some('2'), Some('3')]);
    }

    #[test]
    fn a_layout_of_one_column_shows_the_view_alone() -> anyhow::Result<()> {
        let store = Store::<FileSelectOptions>::default();
        let mut setup = Harness::new(Blank)?;
        setup.with_root_widget_context(|_: &mut Blank, context| {
            store
                .handle()
                .update(context, |options| options.columns.layout = PaneLayout::One)
        })?;
        drop(setup);
        let (_root, mut harness) = browser(&["a.txt"], &store)?;
        let hidden = |harness: &mut Harness| -> anyhow::Result<bool> {
            let current = harness.with_root_widget(|browser: &mut FileSelect| {
                browser.nodes().expect("mounted").current
            });
            Ok(harness
                .canopy
                .with_root_view(|view| view.view_of(current).is_none_or(|view| view.outer.w == 0)))
        };
        assert!(
            hidden(&mut harness)?,
            "the current listing is hidden from the start"
        );
        assert!(
            harness.with_root_widget_context(|browser: &mut FileSelect, context| {
                Ok(browser.view_focused(context))
            })?,
            "the view has the keys from the start"
        );
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.panes()),
            1
        );

        // A change of the option shows the columns again, and hides them.
        let handle = store.handle();
        harness.canopy.with_root_context(|context| {
            handle.update(context, |options| {
                options.columns.layout = PaneLayout::Three;
            })
        })?;
        harness.render()?;
        assert!(
            !hidden(&mut harness)?,
            "three columns show the current listing"
        );
        harness.canopy.with_root_context(|context| {
            handle.update(context, |options| options.columns.layout = PaneLayout::One)
        })?;
        harness.render()?;
        assert!(hidden(&mut harness)?, "one column hides it again");
        Ok(())
    }

    #[test]
    fn leaving_flat_style_shows_the_chosen_order_again() -> anyhow::Result<()> {
        let store = Store::<FileSelectOptions>::default();
        let (_root, mut harness) = browser(&["a.txt", "b.txt"], &store)?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_order(context, Order::Size)
        })?;
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, true)
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.order()),
            Order::Alphabetic,
            "flat style sorts by name"
        );
        assert_eq!(
            store.current().files.order,
            Order::Size,
            "the option keeps its value"
        );
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, false)
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.order()),
            Order::Size,
            "leaving flat style shows the option again"
        );

        // Another listing option keeps flat style's order.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_flat(context, true)?;
            browser.toggle_dotfiles(context)
        })?;
        assert_eq!(
            harness.with_root_widget(|browser: &mut FileSelect| browser.order()),
            Order::Alphabetic,
            "a change of hidden files keeps the overlay"
        );
        Ok(())
    }

    #[test]
    fn the_changes_filter_shows_git_beside_the_metadata_option() -> anyhow::Result<()> {
        let store = Store::<FileSelectOptions>::default();
        let (_root, mut harness) = browser(&["a.txt"], &store)?;
        let columns = |harness: &mut Harness| {
            harness.with_root_widget(|browser: &mut FileSelect| browser.columns())
        };
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_changes_only(context, true)
        })?;
        assert_eq!(columns(&mut harness), "git");
        // The option gains git while the filter shows it, so it stays after.
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_column(context, Column::Git, true)?;
            browser.set_changes_only(context, false)
        })?;
        assert_eq!(columns(&mut harness), "git");
        harness.with_root_widget_context(|browser: &mut FileSelect, context| {
            browser.set_column(context, Column::Git, false)
        })?;
        assert_eq!(columns(&mut harness), "");
        Ok(())
    }

    /// A widget that takes no part.
    struct Blank;

    impl canopy::Widget for Blank {}

    #[test]
    fn the_defaults_match_the_browser() {
        let options = FileSelectOptions::default();
        assert!(!options.files.hidden);
        assert_eq!(options.files.order, Order::Natural);
        assert!(options.files.metadata.is_empty());
        assert_eq!(options.columns.layout, PaneLayout::Three);
        assert_eq!(options.columns.widths, WidthPolicy::Auto);
        assert!(options.view.wrap);
        assert!(!options.view.line_numbers);
        assert_eq!(
            Schema::of::<FileSelectOptions>().key_problems(),
            Vec::<String>::new()
        );
    }

    #[test]
    fn options_use_the_script_names() {
        let mut options = FileSelectOptions::default();
        options
            .set(
                "files.metadata",
                &Value::Set(vec!["size".into(), "git".into()]),
            )
            .unwrap();
        assert_eq!(column_set(&options.files.metadata).names(), "git,size");
        options
            .set("columns.layout", &Value::Choice("two".into()))
            .unwrap();
        assert_eq!(options.columns.layout, PaneLayout::Two);
        options
            .set("view.line_numbers", &Value::Bool(true))
            .unwrap();
        assert!(options.view.line_numbers);
    }
}
