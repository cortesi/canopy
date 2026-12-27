use canopy::{
    Canopy, Context, NodeId, Register, Setup, TypedId, Widget, derive_commands,
    error::{Error, Result},
    geom::Point,
    input::{
        BindingOptions, BindingPhase, BindingTier, FrameworkBindingGroup, ModalOptions,
        ModalSession, NavIntent, Opened, key::Key,
    },
    layout::{Direction, Layout, LayoutOverride, ScrollOp},
    style::effects,
    tree::{ChildSlot, FocusDirection, FocusScope},
};
#[cfg(feature = "graphics")]
use canopy_icons::IconCache;

#[cfg(feature = "devtools")]
use crate::inspector::Inspector;
use crate::{
    Button, Container, KeyHint, SearchBar,
    help::{self, BindingList, Help, HelpTree, ModeHelp, Shown},
    input::{CLEAR_INTENT, register_clear_intent},
    menu,
    notice_log::{self, NoticeLog},
    palette::{self, Palette},
    toast::ToastLayer,
};

/// Default root bindings exposed through `root.default_bindings()`.
///
/// Button activation comes first, so an application that takes the root
/// defaults can activate a button without knowing that buttons carry bindings,
/// and can still rebind either afterwards. Control chords carry the standard
/// bindings that typed text must not swallow: `Ctrl+g` opens help even while a
/// field has focus, where `?` is a character to insert. `F1` opens the command
/// palette after the widget, so an embedded terminal keeps its own `F1`.
const DEFAULT_BINDINGS: &str = r#"
button.default_bindings()

canopy.bind({ key = "q", path = "root", description = "Quit", action = command.root.quit() })

canopy.bind({
    key = "Ctrl+g",
    phase = "before_widget",
    tier = "global",
    description = "Show key bindings",
    show_in_help = false,
    action = command.root.toggle_help(),
})

canopy.bind({
    key = "F1",
    tier = "global",
    description = "Show commands",
    action = command.root.toggle_palette(),
})
"#;

/// Additional root bindings installed with developer tools.
#[cfg(feature = "devtools")]
const DEVTOOLS_BINDINGS: &str = r#"
inspector.default_bindings()

canopy.bind({
    key = "ctrl-Right",
    path = "root",
    description = "Toggle inspector",
    action = command.root.toggle_inspector(),
})
canopy.bind({ key = "a", path = "inspector", description = "Focus app", action = command.root.focus_app() })
"#;

/// Without developer tools there are no extra root bindings.
#[cfg(not(feature = "devtools"))]
const DEVTOOLS_BINDINGS: &str = "";

/// Framework binding group used while contextual help is open.
const HELP_BINDINGS: FrameworkBindingGroup = FrameworkBindingGroup::new("root.help");

/// Framework binding group used while the notice log is open.
const NOTICE_BINDINGS: FrameworkBindingGroup = FrameworkBindingGroup::new("root.notices");

/// Framework binding group used while the command palette is open.
const PALETTE_BINDINGS: FrameworkBindingGroup = FrameworkBindingGroup::new("root.palette");

// Typed key for the inspector slot
#[cfg(feature = "devtools")]
canopy::slot!(InspectorSlot: Inspector);

// Typed key for the help slot
canopy::slot!(HelpSlot: Help);

// Typed key for the slot of a menu's help
canopy::slot!(ModeHelpSlot: ModeHelp);

// Typed key for the notice log slot
canopy::slot!(NoticeLogSlot: NoticeLog);

// Typed key for the command palette slot
canopy::slot!(PaletteSlot: Palette);

/// Key for the application subtree under root (widget type varies).
const KEY_APP: &str = "AppSlot";

/// Key for the main pane container (app + inspector).
const KEY_MAIN_PANE: &str = "MainPane";

/// Key for the layer that stacks the live toasts.
const KEY_TOASTS: &str = "Toasts";

/// Key of the effect that dims the main pane behind the keys of a menu.
const MODE_HELP_DIM: &str = "root.mode_help";

/// A Root widget that lives at the base of a Canopy app.
pub struct Root {
    /// Whether the inspector shows at start, which [`Self::install`] reads.
    /// The inspector node's hidden flag holds its visibility after that.
    #[cfg(feature = "devtools")]
    inspector_at_start: bool,
    /// The help modal.
    help: ModalSession,
    /// The modal of the notice log.
    notices: ModalSession,
    /// The modal of the command palette.
    palette: ModalSession,
}

impl Default for Root {
    fn default() -> Self {
        Self::new()
    }
}

#[derive_commands]
impl Root {
    /// Construct a root widget wrapping the application and inspector nodes.
    pub fn new() -> Self {
        Self {
            #[cfg(feature = "devtools")]
            inspector_at_start: false,
            help: ModalSession::new(),
            notices: ModalSession::new(),
            palette: ModalSession::new(),
        }
    }

    /// Return what a panel of the root opens as: `panel` over whatever is
    /// open now, with the keyboard in `list` and the keys of `group`, and the
    /// main pane dimmed behind it.
    fn panel_options(
        &self,
        c: &dyn Context,
        panel: impl Into<NodeId>,
        list: impl Into<NodeId>,
        group: FrameworkBindingGroup,
    ) -> Result<ModalOptions> {
        Ok(ModalOptions::new(c.overlay_owner(), panel, list)
            .with_dim_target(self.main_pane_id(c)?)
            .with_groups([group]))
    }

    /// Start with the inspector open.
    #[cfg(feature = "devtools")]
    #[must_use]
    pub fn with_inspector(mut self, state: bool) -> Self {
        self.inspector_at_start = state;
        self
    }

    /// Keep the toasts above `floor` while it shows, or at the bottom right
    /// again with `None`.
    ///
    /// An application that keeps a band at the bottom of the window, such as
    /// a text editor, names it here, and the toasts stack just above it, so
    /// they never cover what the user types. Any widget may call this: it
    /// finds the toast layer from the root. Without a `Root`, it does nothing.
    pub fn set_toast_floor(context: &mut dyn Context, floor: Option<NodeId>) -> Result<()> {
        let root = context.root_id();
        match context.child_slot_of(root, KEY_TOASTS) {
            Some(layer) => context.set_layout_floor(layer, floor),
            None => Ok(()),
        }
    }

    /// Main pane (app + inspector container) node id.
    fn main_pane_id(&self, c: &dyn Context) -> Result<NodeId> {
        c.child_slot_of(c.node_id(), KEY_MAIN_PANE)
            .ok_or_else(|| Error::Internal("the root has no main pane".into()))
    }

    /// Application node id (inside main pane).
    #[cfg(feature = "devtools")]
    fn app_id(&self, c: &dyn Context) -> Result<NodeId> {
        let main_pane = self.main_pane_id(c)?;
        c.child_slot_of(main_pane, KEY_APP)
            .ok_or_else(|| Error::Internal("the root has no application".into()))
    }

    /// Inspector node id (inside main pane).
    #[cfg(feature = "devtools")]
    fn inspector_id(&self, c: &dyn Context) -> Result<NodeId> {
        let main_pane = self.main_pane_id(c)?;
        Ok(c.get_slot::<InspectorSlot>(main_pane)?.into())
    }

    /// Help node id.
    fn help_id(&self, c: &dyn Context) -> Result<NodeId> {
        Ok(c.get_slot::<HelpSlot>(c.node_id())?.into())
    }

    #[command(group = "Application")]
    /// Exit from the program, restoring terminal state. If help or inspector is
    /// open, close them first.
    ///
    /// This asks nothing. It has no label, so the command palette offers it
    /// only with a key that an application gave it, and an application with a
    /// quit of its own shows only that one.
    pub fn quit(&mut self, c: &mut dyn Context) -> Result<()> {
        if self.help.close(c)?.is_some() {
            return Ok(());
        }
        #[cfg(feature = "devtools")]
        if self.close_inspector(c)? {
            return self.focus_app_first(c);
        }
        c.exit(0);
        Ok(())
    }

    /// Move focus in the specified direction.
    /// @param direction The direction to move focus.
    #[command]
    pub fn focus(&mut self, c: &mut dyn Context, direction: FocusDirection) -> Result<()> {
        c.focus_move(FocusScope::Root, direction)?;
        Ok(())
    }

    /// Hide the inspector, and return whether it showed.
    #[cfg(feature = "devtools")]
    fn close_inspector(&self, c: &mut dyn Context) -> Result<bool> {
        let inspector = self.inspector_id(c)?;
        // The node's hidden flag is the inspector's visibility, so hiding it
        // says whether it showed.
        Ok(c.set_hidden(inspector, true)?.changed())
    }

    /// Focus the first node of the app.
    #[cfg(feature = "devtools")]
    fn focus_app_first(&self, c: &mut dyn Context) -> Result<()> {
        let app = self.app_id(c)?;
        c.focus_first(FocusScope::Node(app))?;
        Ok(())
    }

    /// Show the inspector, and focus its first node.
    #[cfg(feature = "devtools")]
    fn show_inspector(&self, c: &mut dyn Context) -> Result<()> {
        let inspector = self.inspector_id(c)?;
        c.set_hidden(inspector, false)?;
        c.focus_first(FocusScope::Node(inspector))?;
        Ok(())
    }

    #[command(label = "Toggle inspector", group = "Developer tools")]
    /// Toggle inspector visibility.
    #[cfg(feature = "devtools")]
    pub fn toggle_inspector(&mut self, c: &mut dyn Context) -> Result<()> {
        if self.close_inspector(c)? {
            return self.focus_app_first(c);
        }
        self.show_inspector(c)
    }

    #[command(group = "Developer tools")]
    /// If we're currently focused in the inspector, shift focus into the app
    /// pane instead.
    #[cfg(feature = "devtools")]
    pub fn focus_app(&mut self, c: &mut dyn Context) -> Result<()> {
        let inspector = self.inspector_id(c)?;
        let app = self.app_id(c)?;
        if c.is_on_focus_path(inspector) {
            c.focus_first(FocusScope::Node(app))?;
        }
        Ok(())
    }

    /// Show the help modal with contextual bindings and commands.
    fn show_help(&mut self, c: &mut dyn Context) -> Result<()> {
        let help = self.help_id(c)?;
        let list = Help::binding_list_id(c, help)?;
        // The tree is read before the modal opens: the help modal suspends
        // menus, so what they offer could no longer be read.
        let tree = HelpTree::capture(c, c.focused_node())?;
        let options = self.panel_options(c, help, list, HELP_BINDINGS)?;
        match self.help.open(c, options, ())? {
            Opened::Now => {}
            Opened::Already => return Ok(()),
            Opened::Closing => return Err(Error::ModalClosing),
        }
        // Every open starts without a search, as it starts at the top.
        c.with_widget_mut(help, |help: &mut Help, context| help.close_search(context))?;
        c.with_widget_mut(list, |list: &mut BindingList, context| {
            list.set_tree(tree);
            context.scroll(ScrollOp::To(Point::ZERO));
            Ok(())
        })
    }

    /// Hide the help modal.
    fn hide_help(&self, c: &mut dyn Context) -> Result<()> {
        self.help.close(c)?;
        Ok(())
    }

    #[command(hidden)]
    /// Clear the help search, or close help when no search is open.
    pub fn help_escape(&mut self, c: &mut dyn Context) -> Result<()> {
        let help = self.help_id(c)?;
        if !c.with_widget_mut(help, |help: &mut Help, context| help.clear_search(context))? {
            self.hide_help(c)?;
        }
        Ok(())
    }

    #[command(label = "Show key bindings", group = "Help")]
    /// Toggle help modal visibility.
    pub fn toggle_help(&mut self, c: &mut dyn Context) -> Result<()> {
        if self.help.is_open(c) {
            self.hide_help(c)
        } else {
            self.show_help(c)
        }
    }

    /// Show the notice log: every notice the log keeps, newest first.
    fn show_notices(&mut self, c: &mut dyn Context) -> Result<()> {
        let panel: NodeId = c.get_slot::<NoticeLogSlot>(c.node_id())?.into();
        let list = NoticeLog::list_id(c, panel)?;
        let options = self.panel_options(c, panel, list, NOTICE_BINDINGS)?;
        match self.notices.open(c, options, ())? {
            Opened::Now => {}
            Opened::Already => return Ok(()),
            Opened::Closing => return Err(Error::ModalClosing),
        }
        NoticeLog::sync(c, panel)?;
        c.with_widget_mut(list, |_: &mut notice_log::NoticeList, context| {
            context.scroll(ScrollOp::To(Point::ZERO));
            Ok(())
        })
    }

    #[command(hidden)]
    /// Hide the notice log.
    pub fn hide_notices(&mut self, c: &mut dyn Context) -> Result<()> {
        self.notices.close(c)?;
        Ok(())
    }

    #[command(label = "Show notices", group = "Help")]
    /// Toggle the notice log.
    pub fn toggle_notices(&mut self, c: &mut dyn Context) -> Result<()> {
        if self.notices.is_open(c) {
            self.hide_notices(c)
        } else {
            self.show_notices(c)
        }
    }

    /// Show the command palette: the commands that can run from the focus.
    fn show_palette(&mut self, c: &mut dyn Context) -> Result<()> {
        let palette = c.get_slot::<PaletteSlot>(c.node_id())?;
        let field = c.with_widget(palette, Palette::field)?;
        // The commands are read before the modal opens, because the modal
        // admits few of them.
        let commands = palette::commands(c, Self::spec_toggle_palette().id)?;
        let options = self
            .panel_options(c, palette, field, PALETTE_BINDINGS)?
            .with_intents([CLEAR_INTENT]);
        match self.palette.open(c, options, ())? {
            Opened::Now => {}
            Opened::Already => return Ok(()),
            Opened::Closing => return Err(Error::ModalClosing),
        }
        c.with_widget_mut(palette, |palette: &mut Palette, context| {
            palette.show(context, commands)
        })
    }

    #[command(hidden)]
    /// Close the command palette without running a command.
    pub fn hide_palette(&mut self, c: &mut dyn Context) -> Result<()> {
        self.palette.close(c).map(drop)
    }

    #[command(hidden)]
    /// Close the command palette, and run its selected command after that, with
    /// the focus back where it was. Without a selected command, or with the
    /// palette closed, this does nothing.
    pub fn run_from_palette(&mut self, c: &mut dyn Context) -> Result<()> {
        let palette = c.get_slot::<PaletteSlot>(c.node_id())?;
        let call = c.with_widget(palette, |palette: &Palette| palette.selected(c))?;
        // The close is queued before the call, so the call runs without the
        // palette. A call that is refused here fails the dispatch, which
        // discards the close.
        if let Some(call) = call
            && self.palette.close(c)?.is_some()
        {
            c.post(&call)?;
        }
        Ok(())
    }

    #[command(label = "Show commands", group = "Help")]
    /// Show or hide the command palette: the commands that can run now, with
    /// their keys.
    pub fn toggle_palette(&mut self, c: &mut dyn Context) -> Result<()> {
        if self.palette.is_open(c) {
            self.hide_palette(c)
        } else {
            self.show_palette(c)
        }
    }

    /// Install the application, shared help, and enabled developer tools.
    pub fn install<W>(self, canopy: &mut Canopy, app: W) -> Result<TypedId<W>>
    where
        W: Widget + 'static,
    {
        #[cfg(feature = "devtools")]
        let inspector_at_start = self.inspector_at_start;
        let root_id = canopy.replace_root(self)?;
        canopy.with_root_context(|context| {
            let app_id = context.create_detached(app)?;
            // Main pane holds the app beside the inspector. It paints its
            // ground, so the dim behind a modal reaches the cells the app
            // leaves blank.
            let main_pane: NodeId = context
                .create_detached(Container::row().with_fill().named("main_pane"))?
                .into();
            context.attach_slot(main_pane, KEY_APP, app_id)?;
            #[cfg(feature = "devtools")]
            let inspector: NodeId = {
                let inspector = Inspector::install(context)?;
                context.attach_slot(main_pane, InspectorSlot::KEY, inspector)?;
                inspector
            };

            // The toasts and mode help overlay the main pane, and the help
            // modal overlays them all. A modal that the application adds as it
            // mounts comes before them, so the toasts draw over it.
            let toasts = ToastLayer::install(context)?;
            let mode_help = ModeHelp::install(context)?;
            let notices = NoticeLog::install(context)?;
            let help = Help::install(context)?;
            let on_run = Self::callback_run_from_palette(context);
            let on_close = Self::callback_hide_palette(context);
            let palette = Palette::install(context, on_run, on_close)?;
            context.attach_slot(root_id, KEY_MAIN_PANE, main_pane)?;
            context.attach_slot(root_id, KEY_TOASTS, toasts)?;
            context.attach_slot(root_id, ModeHelpSlot::KEY, mode_help)?;
            context.attach_slot(root_id, NoticeLogSlot::KEY, notices)?;
            context.attach_slot(root_id, HelpSlot::KEY, help)?;
            context.attach_slot(root_id, PaletteSlot::KEY, palette)?;
            context.set_hidden(mode_help, true)?;
            context.set_hidden(notices, true)?;
            context.set_hidden(help, true)?;
            context.set_hidden(palette, true)?;

            #[cfg(feature = "devtools")]
            context.set_hidden(inspector, !inspector_at_start)?;
            context.set_layout_override(app_id, LayoutOverride::fill())?;
            Ok(app_id)
        })
    }
}

impl Widget for Root {
    fn layout(&self) -> Layout {
        // Stack layout so the help modal overlays the main pane.
        Layout::fill().direction(Direction::Stack)
    }
}

impl Register for Root {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        #[cfg(feature = "graphics")]
        setup.set_default_icon_provider(Box::new(IconCache::lucide()));
        // Status-bar hints under the root follow the bindings.
        KeyHint::register(setup)?;
        setup.register_default_bindings(
            "root",
            &format!("{DEFAULT_BINDINGS}\n{DEVTOOLS_BINDINGS}"),
        )?;
        #[cfg(feature = "devtools")]
        Inspector::register(setup)?;
        Button::register(setup)?;
        // The help of a menu and the palette take the styles of the menu
        // widget.
        setup.widget_styles(menu::style_rules);
        setup.add_commands::<Help>()?;
        setup.add_commands::<Palette>()?;
        register_clear_intent(setup)?;
        SearchBar::register(setup)?;
        register_help_bindings(setup)?;
        register_notice_bindings(setup)?;
        register_palette_bindings(setup)?;
        setup.register_mode_hook("root.mode_help", sync_mode_help);
        setup.register_notice_hook("root.notice", sync_notice);
        Ok(())
    }
}

/// Show the live toasts, and the notice log's notices.
fn sync_notice(context: &mut dyn Context) -> Result<()> {
    if let Some(layer) = context.child_slot_of(context.node_id(), KEY_TOASTS) {
        ToastLayer::sync(context, layer)?;
    }
    if let Some(panel) = context.child_slot_of(context.node_id(), NoticeLogSlot::KEY) {
        NoticeLog::sync(context, panel)?;
    }
    Ok(())
}

/// Show the keys of a menu while it waits for one, and hide them after.
///
/// The panel sits over the application the way a modal does, so the
/// application dims behind it the way it dims behind a modal.
fn sync_mode_help(context: &mut dyn Context) -> Result<()> {
    let Some(overlay) = context.child_slot_of(context.node_id(), ModeHelpSlot::KEY) else {
        return Ok(());
    };
    let shown = ModeHelp::sync(context, overlay)?;
    let Some(main_pane) = context.child_slot_of(context.node_id(), KEY_MAIN_PANE) else {
        return Ok(());
    };
    // A panel that stays up keeps its dim, so the fade runs once.
    match shown {
        Shown::Opened => context.set_effect(main_pane, MODE_HELP_DIM, Some(effects::modal_dim())),
        Shown::Kept => Ok(()),
        Shown::Hidden => context.set_effect(main_pane, MODE_HELP_DIM, None),
    }
}

/// Register the Root-owned controls admitted by the help modal.
///
/// Esc and `/` act after the widget, so the search field takes them as text
/// and as its own cancel. While the field has the keyboard, the scroll keys
/// it does not use scroll the results instead. Ctrl+g acts everywhere, and
/// help does not list it.
fn register_help_bindings(setup: &mut Setup) -> Result<()> {
    let panel = "/root/help/**/";
    setup
        .keys(HELP_BINDINGS, panel)
        .scroll("binding")
        .key(
            "Esc",
            "Clear the search, or close help",
            Root::call_help_escape(),
        )
        .key("/", "Search key bindings", Help::call_start_search())
        .bind()?;
    setup.bind(
        Key::parse_spec("Ctrl+g")?,
        BindingOptions::new(BindingTier::Framework(HELP_BINDINGS), "Close help")
            .with_path(panel.parse()?)
            .with_phase(BindingPhase::BeforeWidget)
            .hidden(),
        Root::call_toggle_help().into(),
    )?;
    setup
        .keys(HELP_BINDINGS, &format!("{panel}{}/**/", help::SEARCH_NAME))
        .key("Up", "Scroll up", Help::call_scroll_results(-1))
        .key("Down", "Scroll down", Help::call_scroll_results(1))
        .key("PageUp", "Page up", Help::call_page_results(-1))
        .key("PageDown", "Page down", Help::call_page_results(1))
        .before_widget()
        .bind()
}

/// Register the Root-owned controls admitted by the notice log.
fn register_notice_bindings(setup: &mut Setup) -> Result<()> {
    setup
        .keys(NOTICE_BINDINGS, "/root/notice_log/**/")
        .scroll("notice")
        .key("Esc", "Close the notice log", Root::call_hide_notices())
        .bind()
}

/// Register the Root-owned controls admitted by the command palette. The field
/// has the keyboard, and takes Enter, Esc, and every other key that edits.
fn register_palette_bindings(setup: &mut Setup) -> Result<()> {
    setup
        .keys(PALETTE_BINDINGS, "/root/palette/**/")
        .key("Up", "Previous command", NavIntent::Up)
        .key("Down", "Next command", NavIntent::Down)
        .key("PageUp", "Page up", NavIntent::PageUp)
        .key("PageDown", "Page down", NavIntent::PageDown)
        .bind()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell as LocalCell;

    #[cfg(feature = "devtools")]
    use canopy::layout::FrameMode;
    use canopy::{
        CanopyBuilder, Context, EventOutcome, NodeName, ViewContext, Widget,
        commands::{CommandNode, CommandSpec, CommandStatus},
        error::Result,
        geom::{Line, Point, Size},
        input::{BindingSnapshot, BindingTier, Event, ModalToken, key},
        layout::{Layout, LayoutOverride},
        render::{Cell, NopBackend, Render},
        testing::harness::Harness,
    };

    use super::*;
    thread_local! {
        /// Key and mouse events seen by `FocusLeaf` on this test's thread.
        static APP_EVENTS: LocalCell<usize> = const { LocalCell::new(0) };
    }

    struct App;

    impl CommandNode for App {
        fn commands() -> &'static [&'static CommandSpec] {
            &[]
        }
    }

    impl Widget for App {}

    struct RowApp;

    impl CommandNode for RowApp {
        fn commands() -> &'static [&'static CommandSpec] {
            &[]
        }
    }

    impl Widget for RowApp {
        fn layout(&self) -> Layout {
            Layout::row()
        }
    }

    /// Focusable leaf that accepts the `Q` key.
    struct FocusLeaf {
        name: &'static str,
    }

    impl FocusLeaf {
        fn new(name: &'static str) -> Self {
            Self { name }
        }
    }

    impl CommandNode for FocusLeaf {
        fn commands() -> &'static [&'static CommandSpec] {
            &[]
        }
    }

    impl Widget for FocusLeaf {
        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }

        fn on_event(&mut self, event: &Event, _ctx: &mut dyn Context) -> Result<EventOutcome> {
            if matches!(event, Event::Mouse(_)) {
                APP_EVENTS.with(|count| count.set(count.get() + 1));
            }
            Ok(EventOutcome::Ignore)
        }

        fn accepts_key(&self, key: key::Key, _ctx: &dyn ViewContext) -> bool {
            key == 'Q'
        }

        fn on_key(&mut self, _key: key::Key, _ctx: &mut dyn Context) -> Result<()> {
            APP_EVENTS.with(|count| count.set(count.get() + 1));
            Ok(())
        }

        fn name(&self) -> NodeName {
            NodeName::convert(self.name)
        }
    }

    /// App whose only command fails as an application does.
    struct FailingApp;

    #[derive_commands]
    impl FailingApp {
        /// Fail with an application error.
        #[command]
        fn fail(&self) -> Result<()> {
            Err(Error::app("disk full"))
        }
    }

    impl Widget for FailingApp {}

    /// App with one command that is always disabled and one that is not.
    struct GatedApp;

    #[derive_commands]
    impl GatedApp {
        /// Never runs.
        #[command(enabled = "never")]
        fn gated(&self) -> Result<()> {
            Ok(())
        }

        /// Always runs.
        #[command]
        fn free(&self) -> Result<()> {
            Ok(())
        }

        /// Disable a command.
        fn never(&self, _ctx: &dyn ViewContext) -> Result<CommandStatus> {
            Ok(CommandStatus::Disabled("never".into()))
        }
    }

    impl Widget for GatedApp {}

    #[test]
    fn a_menu_leaves_out_keys_whose_commands_are_disabled() -> Result<()> {
        let mut canopy = CanopyBuilder::new()
            .configure(|setup| {
                Root::register(setup)?;
                setup.add_commands::<GatedApp>()
            })
            .build()?;
        Root::new().install(&mut canopy, GatedApp)?;
        let mut harness = Harness::from_canopy(canopy, Size::new(60, 14))?;
        harness.script(
            r#"
            canopy.bind({ key = "m", description = "Menu", action = canopy.menu("things") })
            canopy.keymap({
                mode = "things",
                { key = "g", description = "Gated thing", action = command.gated_app.gated() },
                { key = "f", description = "Free thing", action = command.gated_app.free() },
            })
            "#,
        )?;
        harness.render()?;
        harness.key('m')?;
        let screen = harness.screen();
        assert!(screen.contains("Free thing"), "{screen}");
        assert!(!screen.contains("Gated thing"), "{screen}");
        Ok(())
    }

    #[test]
    fn root_shows_a_failure_as_an_error_toast() -> Result<()> {
        let mut canopy = CanopyBuilder::new()
            .configure(|setup| {
                Root::register(setup)?;
                setup.add_commands::<FailingApp>()
            })
            .build()?;
        Root::new().install(&mut canopy, FailingApp)?;
        let mut harness = Harness::from_canopy(canopy, Size::new(30, 4))?;
        harness
            .script(r#"canopy.bind({ key = "x", description = "Fail", action = command.failing_app.fail() })"#)?;
        harness.render()?;
        assert!(!harness.tbuf().contains_text("disk full"));

        harness.key('x')?;
        // The card rests above the bottom row, so the app's footer shows.
        let Point { x: column, y: row } = harness
            .locate("disk full")
            .expect("the failure shows as a toast")
            .tl;
        assert_eq!(
            row,
            2,
            "the toast rests above the bottom row:\n{}",
            harness.screen()
        );
        let resolve = |name: &str| {
            harness
                .canopy
                .style()
                .resolve(name)
                .resolve_solid()
                .expect("the toast style is solid")
        };
        let text = resolve("root/toast/error");
        let edge = resolve("root/toast/error/edge");
        let cell = harness
            .buf()
            .get(Point { x: column, y: 2 })
            .expect("a message cell");
        assert_eq!(cell.style.fg, text.fg);
        let edge_cell = harness
            .buf()
            .get(Point {
                x: column - 2,
                y: 2,
            })
            .expect("the edge cell");
        assert_eq!(
            edge_cell.style.bg, edge.bg,
            "the edge takes the error colour"
        );

        // Input leaves the toast to its time.
        harness.key('z')?;
        assert!(harness.tbuf().contains_text("disk full"));
        assert_eq!(harness.canopy.notices().len(), 1, "the record stays");
        Ok(())
    }

    fn setup_root_tree() -> Result<(Canopy, NopBackend, NodeId, NodeId)> {
        let mut canopy = CanopyBuilder::new().configure(Root::register).build()?;

        let app_id = Root::new().install(&mut canopy, App)?;
        let (left, right) = canopy.with_root_context(|context| {
            let left = context.create_detached(FocusLeaf::new("left"))?;
            let right = context.create_detached(FocusLeaf::new("right"))?;
            context.set_children(app_id, vec![left.into(), right.into()])?;
            context
                .set_layout_override(app_id, LayoutOverride::fill().direction(Direction::Row))?;
            context.set_layout_override(left, LayoutOverride::fill())?;
            context.set_layout_override(right, LayoutOverride::fill())?;
            Ok((left, right))
        })?;
        canopy.set_screen_size(Size::new(60, 14))?;

        let mut backend = NopBackend::new();
        canopy.render(&mut backend)?;

        Ok((canopy, backend, left.into(), right.into()))
    }

    fn install_help_trigger(canopy: &mut Canopy) -> Result<()> {
        canopy
            .eval_script(
                r#"
            canopy.bind({
                key = "Ctrl+g",
                phase = "before_widget",
                tier = "global",
                description = "Show key bindings",
                show_in_help = false,
                action = command.root.toggle_help(),
            })
            "#,
            )
            .map(|_| ())
    }

    fn binding_list_id(canopy: &Canopy) -> NodeId {
        let matches = canopy
            .with_root_view(|context| context.find_nodes("root/help/**/binding_list"))
            .expect("valid binding filter");
        assert_eq!(matches.len(), 1);
        matches[0]
    }

    fn modal_snapshot(canopy: &mut Canopy) -> Result<BindingSnapshot> {
        let list = binding_list_id(canopy);
        canopy.with_root_context(|context| {
            context.with_widget_mut(list, |list: &mut BindingList, _context| {
                list.snapshot()
                    .cloned()
                    .ok_or_else(|| Error::NotFound("help snapshot".to_string()))
            })
        })
    }

    fn send_key(canopy: &mut Canopy, key: &str) -> Result<()> {
        canopy
            .eval_script(&format!("canopy.send_key({key:?})"))
            .map(|_| ())
    }

    fn run_script(canopy: &mut Canopy, script: &str) -> Result<()> {
        canopy.eval_script(script).map(|_| ())
    }

    #[test]
    fn install_app_preserves_app_layout_direction() -> Result<()> {
        let mut canopy = CanopyBuilder::new().configure(Root::register).build()?;

        let app = Root::new().install(&mut canopy, RowApp)?;
        let layout = canopy.with_root_view(|context| context.layout_of(app));

        assert_eq!(layout.map(|layout| layout.direction), Some(Direction::Row));
        Ok(())
    }

    #[test]
    #[cfg(feature = "devtools")]
    fn inspector_pane_draws_its_frame() -> Result<()> {
        let mut canopy = CanopyBuilder::new().configure(Root::register).build()?;
        canopy.set_frame_mode(FrameMode::Glyphs);
        Root::new().with_inspector(true).install(&mut canopy, App)?;

        let mut harness = Harness::from_canopy(canopy, Size::new(40, 8))?;
        harness.render()?;

        let lines = harness.tbuf().lines();
        assert!(
            lines[0].contains('\u{256d}'),
            "inspector frame top corner missing: {lines:?}"
        );
        assert!(
            lines[7].contains('\u{2570}'),
            "inspector frame bottom corner missing: {lines:?}"
        );
        Ok(())
    }

    #[test]
    #[cfg(feature = "devtools")]
    fn regression_the_inspector_toggles_from_its_shown_state() -> Result<()> {
        let mut canopy = CanopyBuilder::new().configure(Root::register).build()?;
        canopy.set_frame_mode(FrameMode::Glyphs);
        Root::new().with_inspector(true).install(&mut canopy, App)?;
        let mut harness = Harness::from_canopy(canopy, Size::new(40, 8))?;
        harness.render()?;
        let framed = |harness: &Harness| harness.tbuf().lines()[0].contains('\u{256d}');
        assert!(framed(&harness), "with_inspector(true) opens it at start");

        // Something other than the root hides the inspector node.
        harness.with_root_widget_context(|root: &mut Root, ctx| {
            let inspector = root.inspector_id(ctx)?;
            ctx.set_hidden(inspector, true)?;
            Ok(())
        })?;
        harness.render()?;
        assert!(!framed(&harness));
        harness.with_root_widget_context(|root: &mut Root, ctx| root.toggle_inspector(ctx))?;
        harness.render()?;
        assert!(
            framed(&harness),
            "a toggle of the hidden inspector shows it"
        );
        harness.with_root_widget_context(|root: &mut Root, ctx| root.toggle_inspector(ctx))?;
        harness.render()?;
        assert!(!framed(&harness), "a second toggle hides it");
        Ok(())
    }

    #[test]
    fn test_root_focus_dir_commands_via_script() -> Result<()> {
        let (mut canopy, mut backend, left, _right) = setup_root_tree()?;

        assert_eq!(
            canopy.with_root_view(|context| context.focused_within(context.root_id())),
            Some(left)
        );

        run_script(
            &mut canopy,
            include_str!("../tests/luau/root_focus_dir.luau"),
        )?;
        assert_eq!(
            canopy.with_root_view(|context| context.focused_within(context.root_id())),
            Some(left)
        );

        canopy.render(&mut backend)?;
        assert!(
            canopy
                .with_root_view(|context| context.focused_within(context.root_id()))
                .is_some()
        );

        Ok(())
    }

    #[test]
    fn test_root_focus_next_prev_commands_via_script() -> Result<()> {
        let (mut canopy, mut backend, left, _right) = setup_root_tree()?;

        assert_eq!(
            canopy.with_root_view(|context| context.focused_within(context.root_id())),
            Some(left)
        );

        run_script(
            &mut canopy,
            include_str!("../tests/luau/root_focus_order.luau"),
        )?;
        assert_eq!(
            canopy.with_root_view(|context| context.focused_within(context.root_id())),
            Some(left)
        );

        canopy.render(&mut backend)?;
        assert!(
            canopy
                .with_root_view(|context| context.focused_within(context.root_id()))
                .is_some()
        );

        Ok(())
    }

    #[test]
    fn help_opens_synchronously_from_a_command_and_restores_exact_focus() -> Result<()> {
        let (mut canopy, mut backend, left, _right) = setup_root_tree()?;
        install_help_trigger(&mut canopy)?;
        let before = canopy.available_bindings(Some(left))?;
        assert!(
            before.bindings.iter().any(|binding| {
                binding.input == Key::parse_spec("ctrl-g").unwrap() && !binding.show_in_help
            }),
            "the help trigger stays available to diagnostics"
        );

        canopy.eval_script("root.toggle_help()")?;

        let list = binding_list_id(&canopy);
        assert_eq!(
            canopy.with_root_view(|context| context.focused_node()),
            Some(list)
        );
        let live = canopy.available_bindings(None)?;
        assert_eq!(live.framework_group, Some(HELP_BINDINGS));
        assert!(
            live.bindings.iter().any(|binding| {
                binding.input == Key::parse_spec("ctrl-g").unwrap() && !binding.show_in_help
            }),
            "the closing chord also stays active while omitted from help"
        );
        assert!(canopy.available_bindings(Some(left))?.bindings.is_empty());
        let installed = modal_snapshot(&mut canopy)?;
        assert_eq!(
            installed
                .bindings
                .iter()
                .map(|binding| binding.id)
                .collect::<Vec<_>>(),
            before
                .bindings
                .iter()
                .map(|binding| binding.id)
                .collect::<Vec<_>>()
        );

        send_key(&mut canopy, "ctrl-g")?;
        canopy.render(&mut backend)?;
        assert_eq!(
            canopy.with_root_view(|context| context.focused_within(context.root_id())),
            Some(left)
        );
        assert_eq!(canopy.available_bindings(None)?.framework_group, None);
        Ok(())
    }

    #[test]
    fn repeated_show_keeps_the_owned_snapshot_and_scroll_position() -> Result<()> {
        let (mut canopy, mut backend, _left, _right) = setup_root_tree()?;
        install_help_trigger(&mut canopy)?;
        canopy.eval_script(
            r#"
            local keys: {string} = { "b", "c", "d", "e", "f", "g", "h", "i", "j", "k",
                "l", "m", "n", "o", "p", "r", "s", "t", "u", "v", "w", "x", "y", "z" }
            for _, key: string in keys do
                canopy.bind({ key = key, description = "Extra binding", action = function() end })
            end
            "#,
        )?;
        send_key(&mut canopy, "ctrl-g")?;
        canopy.render(&mut backend)?;
        let list = binding_list_id(&canopy);
        let before = modal_snapshot(&mut canopy)?;
        send_key(&mut canopy, "Down")?;
        canopy.render(&mut backend)?;
        let scroll = canopy
            .with_root_view(|context| context.view_of(list).expect("binding-list view").scroll);

        canopy.with_root_context(|context| {
            context.with_widget_mut(context.node_id(), |root: &mut Root, context| {
                root.show_help(context)
            })
        })?;

        let after = modal_snapshot(&mut canopy)?;
        assert_eq!(
            after
                .bindings
                .iter()
                .map(|binding| binding.id)
                .collect::<Vec<_>>(),
            before
                .bindings
                .iter()
                .map(|binding| binding.id)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            canopy.with_root_view(|context| {
                context.view_of(list).expect("binding-list view").scroll
            }),
            scroll
        );
        send_key(&mut canopy, "ctrl-g")?;
        Ok(())
    }

    #[test]
    fn help_isolates_application_bindings_widgets_and_mouse_capture() -> Result<()> {
        APP_EVENTS.with(|count| count.set(0));
        let (mut canopy, mut backend, left, _right) = setup_root_tree()?;
        install_help_trigger(&mut canopy)?;
        canopy.eval_script(
            r#"
            canopy.bind({ key = "x", description = "Leak sentinel", action = function()
                canopy.enter_mode("leaked")
            end })
            local keys: {string} = { "b", "c", "d", "e", "f", "g", "h", "i", "j", "k",
                "l", "m", "n", "o", "p", "r", "s", "t", "u", "v", "w", "y", "z" }
            for _, key: string in keys do
                canopy.bind({ key = key, description = "Extra binding", action = function() end })
            end
            "#,
        )?;
        canopy.with_context(left, |context| {
            context.capture_mouse()?;
            Ok(())
        })?;

        send_key(&mut canopy, "ctrl-g")?;
        canopy.render(&mut backend)?;
        assert!(!canopy.with_context(left, |context| Ok(context.has_mouse_capture()))?);
        send_key(&mut canopy, "x")?;
        send_key(&mut canopy, "Q")?;
        let list = binding_list_id(&canopy);
        let view =
            canopy.with_root_view(|context| context.view_of(list).expect("binding-list view"));
        let x = view.content.tl.x + i32::try_from(view.content.w.saturating_sub(1)).unwrap();
        let y = view.content.tl.y + i32::try_from(view.content.h.saturating_sub(1)).unwrap();
        canopy.eval_script(&format!(
            r#"
            local corner = {{ x = {x}, y = {y} }}
            canopy.send_mouse("ScrollDown", corner)
            canopy.send_click(corner)
            "#
        ))?;
        canopy.eval_script("canopy.send_click({ x = 1, y = 1 })")?;
        canopy.render(&mut backend)?;
        assert_eq!(canopy.mode(), None);
        assert_eq!(APP_EVENTS.with(LocalCell::get), 0);

        send_key(&mut canopy, "ctrl-g")?;
        send_key(&mut canopy, "x")?;
        assert_eq!(canopy.mode(), Some("leaked"));
        send_key(&mut canopy, "Q")?;
        assert_eq!(APP_EVENTS.with(LocalCell::get), 1);
        Ok(())
    }

    #[test]
    fn failed_outer_dispatch_keeps_help_close_retryable() -> Result<()> {
        let (mut canopy, _backend, left, _right) = setup_root_tree()?;
        canopy.eval_script("root.toggle_help()")?;
        let before = modal_snapshot(&mut canopy)?;
        let result = canopy.with_root_context(|context| {
            context.dispatch_exact(context.node_id(), &Root::call_toggle_help())?;
            Err::<(), _>(Error::Invalid("outer dispatch failed".into()))
        });
        assert!(result.is_err());
        assert_eq!(
            canopy.available_bindings(None)?.framework_group,
            Some(HELP_BINDINGS)
        );
        assert_eq!(
            modal_snapshot(&mut canopy)?.bindings.len(),
            before.bindings.len()
        );
        canopy.eval_script("root.toggle_help()")?;
        assert_eq!(canopy.available_bindings(None)?.framework_group, None);
        assert_eq!(
            canopy.with_root_view(|context| context.focused_node()),
            Some(left)
        );
        Ok(())
    }

    #[test]
    fn stale_origin_falls_back_inside_the_saved_pane() -> Result<()> {
        let (mut canopy, _backend, left, right) = setup_root_tree()?;
        install_help_trigger(&mut canopy)?;
        send_key(&mut canopy, "ctrl-g")?;
        canopy.with_root_context(|context| context.remove_subtree(left))?;

        send_key(&mut canopy, "ctrl-g")?;

        assert_eq!(
            canopy.with_root_view(|context| context.focused_within(context.root_id())),
            Some(right)
        );
        Ok(())
    }

    #[test]
    fn failed_open_preserves_focus_capture_and_token_balance() -> Result<()> {
        let (mut canopy, _backend, left, _right) = setup_root_tree()?;
        let help = canopy
            .with_root_view(|context| context.find_nodes("root/help"))?
            .into_iter()
            .next()
            .expect("help node");
        canopy.with_context(left, |context| {
            context.capture_mouse()?;
            Ok(())
        })?;
        canopy.with_root_context(|context| context.remove_subtree(help))?;

        assert!(canopy.eval_script("root.toggle_help()").is_err());

        assert_eq!(
            canopy.with_root_view(|context| context.focused_within(context.root_id())),
            Some(left)
        );
        assert_eq!(canopy.available_bindings(None)?.framework_group, None);
        assert!(canopy.with_context(left, |context| Ok(context.has_mouse_capture()))?);
        Ok(())
    }

    #[test]
    fn replacing_an_open_root_retires_its_modal_bindings() -> Result<()> {
        let (mut canopy, _backend, _left, _right) = setup_root_tree()?;
        install_help_trigger(&mut canopy)?;
        send_key(&mut canopy, "ctrl-g")?;
        assert_eq!(
            canopy.available_bindings(None)?.framework_group,
            Some(HELP_BINDINGS)
        );

        canopy.replace_root(App)?;

        assert_eq!(canopy.available_bindings(None)?.framework_group, None);
        Ok(())
    }

    /// Application that draws one word in its top left corner.
    struct Banner;

    impl CommandNode for Banner {
        fn commands() -> &'static [&'static CommandSpec] {
            &[]
        }
    }

    impl Widget for Banner {
        fn render(&mut self, render: &mut Render, _ctx: &dyn ViewContext) -> Result<()> {
            render.text("text", Line::new(0, 0, 6), "BANNER")
        }
    }

    #[test]
    fn help_overlays_the_dimmed_application() -> Result<()> {
        let mut canopy = CanopyBuilder::new().configure(Root::register).build()?;
        Root::new().install(&mut canopy, Banner)?;
        canopy.set_screen_size(Size::new(60, 14))?;
        let mut backend = NopBackend::new();
        let mut corner = |canopy: &mut Canopy| -> Result<Cell> {
            canopy.render(&mut backend)?;
            Ok(canopy.snapshot().expect("published frame").buffer.cells()[0].clone())
        };
        let before = corner(&mut canopy)?;
        assert_eq!(before.ch, 'B');

        canopy.eval_script("root.toggle_help()")?;
        let during = corner(&mut canopy)?;
        assert_eq!(during.ch, 'B', "help leaves the application visible");
        assert_ne!(
            (during.style.fg, during.style.bg),
            (before.style.fg, before.style.bg),
            "help dims the application"
        );

        canopy.eval_script("root.toggle_help()")?;
        let after = corner(&mut canopy)?;
        assert_eq!(
            (after.style.fg, after.style.bg),
            (before.style.fg, before.style.bg),
            "closing help restores the application"
        );
        Ok(())
    }

    #[test]
    fn a_waiting_mode_dims_the_application_behind_its_panel() -> Result<()> {
        let mut canopy = CanopyBuilder::new().configure(Root::register).build()?;
        Root::new().install(&mut canopy, Banner)?;
        canopy.set_screen_size(Size::new(60, 14))?;
        install_help_trigger(&mut canopy)?;
        canopy.eval_script(
            r#"
            canopy.bind({ key = "o", description = "Options", action = canopy.menu("options") })
            canopy.keymap({
                mode = "options",
                { key = "h", description = "hidden", action = function() end },
            })
            "#,
        )?;
        let mut backend = NopBackend::new();
        let mut corner = |canopy: &mut Canopy| -> Result<Cell> {
            canopy.render(&mut backend)?;
            Ok(canopy.snapshot().expect("published frame").buffer.cells()[0].clone())
        };
        let colors = |cell: &Cell| (cell.style.fg, cell.style.bg);
        // The application shades the main pane too, and the menu leaves its
        // effect alone.
        let plain = corner(&mut canopy)?;
        canopy.with_root_context(|context| {
            let main_pane = context
                .child_slot_of(context.node_id(), KEY_MAIN_PANE)
                .expect("main pane");
            context.set_effect(main_pane, "test.shade", Some(effects::brightness(0.8)))
        })?;
        let before = corner(&mut canopy)?;
        assert_ne!(colors(&before), colors(&plain));

        send_key(&mut canopy, "o")?;
        let during = corner(&mut canopy)?;
        assert_eq!(during.ch, before.ch, "the application stays visible");
        assert_ne!(
            colors(&during),
            colors(&before),
            "the menu dims the application"
        );

        // Contextual help replaces the panel and dims the application itself.
        send_key(&mut canopy, "ctrl-g")?;
        assert_ne!(colors(&corner(&mut canopy)?), colors(&before));
        send_key(&mut canopy, "ctrl-g")?;

        send_key(&mut canopy, "x")?;
        assert_eq!(
            colors(&corner(&mut canopy)?),
            colors(&before),
            "ending the menu restores the application"
        );
        Ok(())
    }

    #[test]
    fn a_menu_shows_its_keys_until_the_next_key() -> Result<()> {
        let (mut canopy, _backend, _left, _right) = setup_root_tree()?;
        install_help_trigger(&mut canopy)?;
        run_script(
            &mut canopy,
            r#"
            canopy.bind({ key = "a", description = "Default key", action = function() end })
            canopy.bind({ key = "p", description = "Pane keys", action = canopy.menu("panes") })
            canopy.keymap({
                mode = "panes",
                { key = "e", description = "Equal widths", action = function() end },
            })

            canopy.send_key("p")
            canopy.prepare()
            local screen = canopy.screen_text()
            canopy.assert(screen:find("panes") ~= nil, "the panel should name the mode")
            canopy.assert(screen:find("Equal widths") ~= nil, "the panel should list the mode keys")
            canopy.assert(screen:find("Default key") == nil, "the panel should omit other keys")
            local named = {}
            for _, node in assert(canopy.snapshot()).nodes do
                if node.displayed and node.semantics.role == "menu" then
                    table.insert(named, node.semantics)
                end
            end
            canopy.assert(#named == 1 and named[1].label == "panes", "a frame should name the panel")
            canopy.assert(named[1].value == nil, "nothing is selected in the panel")
            -- The panel sits in the middle of the 60 by 14 screen, as every
            -- other modal panel does.
            local panel = assert(canopy.node_info(assert(canopy.find_node("**/mode_help/**/menu_list"))).rect)
            local middle_x = panel.x + panel.w / 2
            local middle_y = panel.y + panel.h / 2
            canopy.assert(math.abs(middle_x - 30) <= 1, "the panel should centre across: " .. middle_x)
            canopy.assert(math.abs(middle_y - 7) <= 1, "the panel should centre down: " .. middle_y)

            canopy.send_key("x")
            canopy.prepare()
            canopy.assert(canopy.mode() == nil, "any key should end the mode")
            canopy.assert(
                not canopy.shows("Equal widths"),
                "the panel should hide when the mode ends"
            )

            canopy.send_key("p")
            canopy.send_key("ctrl-g")
            canopy.prepare()
            canopy.assert(
                not canopy.shows("Equal widths"),
                "contextual help should not show the panel"
            )
            canopy.send_key("ctrl-g")
            "#,
        )
    }

    #[test]
    fn a_menu_with_more_keys_than_rows_scrolls() -> Result<()> {
        let (mut canopy, _backend, _left, _right) = setup_root_tree()?;
        run_script(
            &mut canopy,
            r#"
            canopy.bind({ key = "p", description = "Pane keys", action = canopy.menu("panes") })
            local keys: any = { mode = "panes" }
            for key in ("abcdefghijklmnop"):gmatch(".") do
                table.insert(keys, { key = key, description = "Action " .. key, action = function() end })
            end
            canopy.keymap(keys)

            local function wheel_down()
                local panel = assert(canopy.find_node("**/mode_help/**/menu_list"))
                for _ = 1, 10 do
                    canopy.send_mouse("ScrollDown", panel)
                end
                canopy.prepare()
            end

            canopy.send_key("p")
            canopy.prepare()
            canopy.assert(canopy.shows("Action a"), "the panel opens at its top")
            canopy.assert(not canopy.shows("Action p"), "the last key is past the view")
            wheel_down()
            canopy.assert(canopy.mode() == "panes", "the wheel leaves the mode waiting")
            canopy.assert(canopy.shows("Action p"), "the wheel scrolls to the last key")
            canopy.assert(not canopy.shows("Action a"), "the first key scrolls away")

            canopy.send_key("x")
            canopy.prepare()
            canopy.assert(canopy.mode() == nil, "any other key ends the mode")
            canopy.send_key("p")
            canopy.prepare()
            canopy.assert(canopy.shows("Action a"), "the panel opens again at its top")
            canopy.send_key("x")
            "#,
        )
    }

    #[test]
    fn a_menu_that_opens_from_a_menu_starts_at_its_top() -> Result<()> {
        let (mut canopy, _backend, _left, _right) = setup_root_tree()?;
        run_script(
            &mut canopy,
            r#"
            canopy.bind({ key = "p", description = "Pane keys", action = canopy.menu("panes") })
            local function menu(mode: string, label: string, first: any)
                local keys: any = { mode = mode }
                for key in ("abcdefghijklmnop"):gmatch(".") do
                    local action = if key == "a" then first else function() end
                    table.insert(keys, { key = key, description = label .. key, action = action })
                end
                canopy.keymap(keys)
            end
            menu("panes", "Pane ", canopy.menu("splits"))
            menu("splits", "Split ", function() end)

            canopy.send_key("p")
            canopy.prepare()
            local panel = assert(canopy.find_node("**/mode_help/**/menu_list"))
            for _ = 1, 10 do
                canopy.send_mouse("ScrollDown", panel)
            end
            canopy.prepare()
            canopy.assert(not canopy.shows("Pane a"), "the first key scrolls away")

            canopy.send_key("a")
            canopy.prepare()
            canopy.assert(canopy.mode() == "splits", "the key opens the second menu")
            canopy.assert(canopy.shows("Split a"), "the second menu shows its first key")
            canopy.send_key("x")
            "#,
        )
    }

    #[test]
    fn help_search_finds_keys_inside_menus_and_names_their_chains() -> Result<()> {
        let (mut canopy, _backend, _left, _right) = setup_root_tree()?;
        install_help_trigger(&mut canopy)?;
        run_script(
            &mut canopy,
            r#"
            canopy.bind({ key = "o", description = "Options", action = canopy.menu("options") })
            canopy.bind({
                key = "x",
                tier = "global",
                description = "Global x",
                action = function() end,
            })
            canopy.keymap({
                mode = "options",
                { key = "s", description = "sort", action = canopy.menu("sort") },
                { key = "h", description = "hidden files", action = function() end },
                { key = "x", description = "shadowed key", action = function() end },
            })
            canopy.keymap({
                mode = "sort",
                { key = "n", description = "by name", action = function() end },
            })
            canopy.assert(#canopy.menu_bindings("options") == 2, "the global key wins x")
            canopy.assert(canopy.menu_bindings("options")[2].menu == "sort", "a menu names its mode")

            local origin = canopy.focused()
            canopy.send_key("ctrl-g")
            canopy.send_key("/")
            canopy.assert(
                canopy.node_info(assert(canopy.focused())).name == "input",
                "slash gives the search field the keyboard"
            )
            canopy.send_key("n")
            canopy.send_key("a")
            canopy.send_key("m")
            canopy.prepare()
            local screen = canopy.screen_text()
            canopy.assert(screen:find("o s n", 1, true) ~= nil, "a result names its chain")
            canopy.assert(
                screen:find("Options › sort › by name", 1, true) ~= nil,
                "a result names the menus on its way"
            )
            canopy.assert(screen:find("1 match", 1, true) ~= nil, "the bar counts the matches")

            canopy.send_key("Backspace")
            canopy.send_key("Backspace")
            canopy.send_key("Backspace")
            canopy.send_key("s")
            canopy.send_key("h")
            canopy.prepare()
            canopy.assert(
                not canopy.shows("shadowed"),
                "a key the global binding takes is not in the menu"
            )

            canopy.send_key("Enter")
            canopy.assert(
                canopy.node_info(assert(canopy.focused())).name == "binding_list",
                "enter gives the list the keyboard and keeps the query"
            )
            canopy.prepare()
            canopy.assert(canopy.shows("o h"), "the results stay")

            canopy.send_key("Esc")
            canopy.prepare()
            canopy.assert(
                canopy.available_bindings().framework_group == "root.help",
                "the first escape clears the search"
            )
            canopy.assert(canopy.shows("Options..."), "the list returns")
            canopy.send_key("Esc")
            canopy.assert(canopy.available_bindings().framework_group == nil, "the next escape closes help")
            canopy.assert(canopy.focused() == origin, "closing help restores focus")

            canopy.send_key("ctrl-g")
            canopy.send_key("/")
            canopy.send_key("q")
            canopy.send_key("ctrl-g")
            canopy.send_key("ctrl-g")
            canopy.prepare()
            canopy.assert(not canopy.shows(" / "), "help opens without a search")
            canopy.send_key("ctrl-g")
            "#,
        )
    }

    #[test]
    fn a_menu_opens_its_mode_and_help_marks_it() -> Result<()> {
        let (mut canopy, _backend, _left, _right) = setup_root_tree()?;
        install_help_trigger(&mut canopy)?;
        run_script(
            &mut canopy,
            r#"
            canopy.bind({ key = "o", description = "Options", action = canopy.menu("options") })
            canopy.keymap({
                mode = "options",
                { key = "o", description = "order", action = canopy.menu("order") },
                { key = "h", description = "hidden", action = function() end },
            })
            canopy.keymap({
                mode = "order",
                { key = "n", description = "natural", action = function() end },
            })

            canopy.send_key("o")
            canopy.assert(canopy.mode() == "options", "a menu should open its mode")
            canopy.prepare()
            local screen = canopy.screen_text()
            canopy.assert(screen:find("order...", 1, true) ~= nil, "a nested menu should be marked")
            canopy.assert(screen:find("hidden...", 1, true) == nil, "an action should not be marked")

            canopy.send_key("o")
            canopy.assert(canopy.mode() == "order", "a menu inside a menu should open its mode")
            canopy.send_key("n")
            canopy.assert(canopy.mode() == nil, "the last key should end the menus")

            local menu = nil
            for _, binding in canopy.bindings() do
                if binding.input == "o" and binding.mode == nil then
                    menu = binding
                end
            end
            canopy.assert(menu ~= nil and menu.action == "menu", "the binding should be a menu")
            canopy.assert(menu ~= nil and menu.menu == "options", "the binding should name its mode")

            canopy.send_key("ctrl-g")
            canopy.prepare()
            canopy.assert(
                canopy.shows("Options..."),
                "help should mark a menu too"
            )
            canopy.send_key("ctrl-g")
            "#,
        )
    }

    #[test]
    fn key_for_names_the_key_that_reaches_an_action() -> Result<()> {
        let (mut canopy, _backend, _left, _right) = setup_root_tree()?;
        install_help_trigger(&mut canopy)?;
        run_script(
            &mut canopy,
            r#"
            canopy.assert(canopy.key_for(command.root.toggle_help()) == "ctrl+g")
            canopy.assert(canopy.key_for(command.root.toggle_notices()) == nil)
            "#,
        )
    }

    #[test]
    fn ctrl_g_opens_help_over_a_framework_modal() -> Result<()> {
        const DIALOG: FrameworkBindingGroup = FrameworkBindingGroup::new("test.dialog");
        let (mut canopy, _backend, _left, right) = setup_root_tree()?;
        install_help_trigger(&mut canopy)?;
        canopy.with_root_context(|context| {
            let app = context.parent_of(right).expect("app node");
            context.open_modal(ModalOptions::new(app, right, right).with_groups([DIALOG]))?;
            Ok(())
        })?;

        send_key(&mut canopy, "ctrl-g")?;
        assert_eq!(
            canopy.available_bindings(None)?.framework_group,
            Some(HELP_BINDINGS),
            "the global help binding reaches through the dialog"
        );
        send_key(&mut canopy, "ctrl-g")?;
        assert_eq!(
            canopy.available_bindings(None)?.framework_group,
            Some(DIALOG),
            "closing help returns to the dialog"
        );
        assert_eq!(
            canopy.with_root_view(|context| context.focused_within(context.root_id())),
            Some(right)
        );
        Ok(())
    }

    /// Open a modal of two focusable leaves over the application, as a picker
    /// is, with the focus in the first leaf. Return its token and that leaf.
    fn open_dialog(canopy: &mut Canopy) -> Result<(ModalToken, NodeId)> {
        canopy.with_root_context(|context| {
            let dialog = context.add_modal(Container::row())?;
            let first = context.add_child(dialog, FocusLeaf::new("first"))?;
            let second = context.add_child(dialog, FocusLeaf::new("second"))?;
            for leaf in [first, second] {
                context.set_layout_override(leaf, LayoutOverride::fill())?;
            }
            let options = ModalOptions::new(context.node_id(), dialog, first);
            Ok((context.open_modal(options)?, first.into()))
        })
    }

    #[test]
    fn a_panel_over_a_modal_outlives_its_focus_and_closes_with_it() -> Result<()> {
        for (command, group) in [
            ("root.toggle_help()", HELP_BINDINGS),
            ("root.toggle_notices()", NOTICE_BINDINGS),
            ("root.toggle_palette()", PALETTE_BINDINGS),
        ] {
            let (mut canopy, _backend, left, _right) = setup_root_tree()?;
            let (dialog, focused) = open_dialog(&mut canopy)?;
            canopy.eval_script(command)?;
            canopy.with_root_context(|context| context.remove_subtree(focused))?;
            assert_eq!(
                canopy.available_bindings(None)?.framework_group,
                Some(group),
                "the panel belongs to the modal, not to the node that had the focus"
            );

            canopy.with_root_context(|context| context.close_modal(dialog))?;
            assert_eq!(canopy.available_bindings(None)?.framework_group, None);
            assert_eq!(
                canopy.with_root_view(|context| context.focused_node()),
                Some(left)
            );
        }
        Ok(())
    }

    #[test]
    fn a_panel_waits_for_the_close_of_the_modal_below_it() -> Result<()> {
        type Show = fn(&mut Root, &mut dyn Context) -> Result<()>;
        for (show, group) in [
            (Root::show_help as Show, HELP_BINDINGS),
            (Root::show_notices as Show, NOTICE_BINDINGS),
            (Root::show_palette as Show, PALETTE_BINDINGS),
        ] {
            let (mut canopy, _backend, _left, _right) = setup_root_tree()?;
            let (dialog, _) = open_dialog(&mut canopy)?;
            let mut harness = Harness::from_canopy(canopy, Size::new(60, 14))?;
            let refused = harness.with_root_widget_context(|root: &mut Root, context| {
                context.close_modal(dialog)?;
                show(root, context)
            });
            assert!(matches!(refused, Err(Error::ModalClosing)), "{refused:?}");
            assert!(
                modal_snapshot(&mut harness.canopy).is_err(),
                "a refused open leaves the panel as it was"
            );

            harness
                .with_root_widget_context(|_: &mut Root, context| context.close_modal(dialog))?;
            harness.with_root_widget_context(show)?;
            assert_eq!(
                harness.canopy.available_bindings(None)?.framework_group,
                Some(group)
            );
        }
        Ok(())
    }

    #[test]
    fn ctrl_g_closes_help() -> Result<()> {
        let (mut canopy, _backend, _left, _right) = setup_root_tree()?;
        install_help_trigger(&mut canopy)?;
        send_key(&mut canopy, "ctrl-g")?;
        assert_eq!(
            canopy.available_bindings(None)?.framework_group,
            Some(HELP_BINDINGS)
        );
        send_key(&mut canopy, "ctrl-g")?;
        assert_eq!(canopy.available_bindings(None)?.framework_group, None);
        Ok(())
    }

    #[test]
    fn reopening_captures_new_application_bindings() -> Result<()> {
        let (mut canopy, _backend, _left, _right) = setup_root_tree()?;
        install_help_trigger(&mut canopy)?;
        send_key(&mut canopy, "ctrl-g")?;
        let first = modal_snapshot(&mut canopy)?;
        send_key(&mut canopy, "ctrl-g")?;
        canopy.eval_script(
            r#"canopy.bind({ key = "z", description = "Added later", action = function() end })"#,
        )?;

        send_key(&mut canopy, "ctrl-g")?;
        let second = modal_snapshot(&mut canopy)?;

        let rows = |snapshot: &BindingSnapshot| {
            snapshot.bindings.iter().any(|binding| {
                binding.input == 'z'
                    && binding.tier == BindingTier::Default
                    && binding.description == "Added later"
            })
        };
        assert!(!rows(&first));
        assert!(rows(&second));
        send_key(&mut canopy, "ctrl-g")?;
        Ok(())
    }
}
