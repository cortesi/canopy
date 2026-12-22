use canopy::{
    Canopy, Context, NodeId, NodeName, Register, Setup, TypedId, ViewContext, Widget,
    derive_commands,
    error::{Error, Result},
    geom::Point,
    input::{
        BindingAction, BindingOptions, BindingPhase, BindingTier, FrameworkBindingGroup,
        ModalBindings, ModalOptions, ModalToken, NavIntent, key::Key,
    },
    layout::{Direction, Layout, LayoutOverride, ScrollOp},
    style::effects,
    tree::{ChildSlot, FocusDirection, FocusScope},
};

#[cfg(feature = "devtools")]
use crate::inspector::Inspector;
use crate::{
    Button, Container, KeyHint,
    help::{self, BindingList, Help, HelpTree, ModeHelp, Shown},
    menu,
    notice_log::{self, NoticeLog},
    toast::ToastLayer,
};

/// Default root bindings exposed through `root.default_bindings()`.
///
/// Button activation comes first, so an application that takes the root
/// defaults can activate a button without knowing that buttons carry bindings,
/// and can still rebind either afterwards. Control chords carry the standard
/// bindings that typed text must not swallow: `Ctrl+g` opens help even while a
/// field has focus, where `?` is a character to insert.
const DEFAULT_BINDINGS: &str = r#"
button.default_bindings()

canopy.bind("q", { path = "root", description = "Quit" }, command.root.quit())

canopy.bind("Ctrl+g", {
    path = "/root/**/",
    phase = "before_widget",
    tier = "global",
    description = "Show key bindings",
    show_in_help = false,
}, command.root.toggle_help())
"#;

/// Additional root bindings installed with developer tools.
#[cfg(feature = "devtools")]
const DEVTOOLS_BINDINGS: &str = r#"
inspector.default_bindings()

canopy.bind("ctrl-Right", {
    path = "root",
    description = "Toggle inspector",
}, command.root.toggle_inspector())
canopy.bind("a", { path = "inspector", description = "Focus app" }, command.root.focus_app())
"#;

/// Without developer tools there are no extra root bindings.
#[cfg(not(feature = "devtools"))]
const DEVTOOLS_BINDINGS: &str = "";

/// Framework binding group used while contextual help is open.
const HELP_BINDINGS: FrameworkBindingGroup = FrameworkBindingGroup::new("root.help");

/// Framework binding group used while the notice log is open.
const NOTICE_BINDINGS: FrameworkBindingGroup = FrameworkBindingGroup::new("root.notices");

// Typed key for the inspector slot
#[cfg(feature = "devtools")]
canopy::slot!(InspectorSlot: Inspector);

// Typed key for the help slot
canopy::slot!(HelpSlot: Help);

// Typed key for the transient mode help slot
canopy::slot!(ModeHelpSlot: ModeHelp);

// Typed key for the notice log slot
canopy::slot!(NoticeLogSlot: NoticeLog);

/// Key for the application subtree under root (widget type varies).
const KEY_APP: &str = "AppSlot";

/// Key for the main pane container (app + inspector).
const KEY_MAIN_PANE: &str = "MainPane";

/// Key for the layer that stacks the live toasts.
const KEY_TOASTS: &str = "Toasts";

/// Key of the effect that dims the main pane behind the keys of a transient
/// mode.
const MODE_HELP_DIM: &str = "root.mode_help";

/// A Root widget that lives at the base of a Canopy app.
pub struct Root {
    /// Whether the inspector shows at start, which [`Self::install`] reads.
    /// The inspector node's hidden flag holds its visibility after that.
    #[cfg(feature = "devtools")]
    inspector_at_start: bool,
    /// Token for the open help modal, if any.
    help_token: Option<ModalToken>,
    /// Token for the open notice log, if any.
    notices_token: Option<ModalToken>,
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
            help_token: None,
            notices_token: None,
        }
    }

    /// Return true when the help modal is open.
    fn help_is_open(&self, context: &dyn ViewContext) -> bool {
        self.help_token
            .is_some_and(|token| context.modal_is_open(token))
    }

    /// Return true when the notice log is open.
    fn notices_is_open(&self, context: &dyn ViewContext) -> bool {
        self.notices_token
            .is_some_and(|token| context.modal_is_open(token))
    }

    /// Return the owner for an overlay modal opened from the current focus.
    ///
    /// An overlay can open over another modal. The root owns it unless that
    /// modal shuts the root out; then the focus inside the modal owns it, and
    /// closing the modal closes the overlay too.
    fn overlay_owner(c: &dyn Context, origin_focus: Option<NodeId>) -> NodeId {
        match origin_focus {
            Some(focus) if !c.modal_admits(c.node_id()) => focus,
            _ => c.node_id(),
        }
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

    #[command]
    /// Exit from the program, restoring terminal state. If help or inspector is
    /// open, close them first.
    pub fn quit(&mut self, c: &mut dyn Context) -> Result<()> {
        if self.help_is_open(c) {
            self.hide_help(c)?;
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

    #[command]
    /// Hide the inspector.
    #[cfg(feature = "devtools")]
    pub fn hide_inspector(&mut self, c: &mut dyn Context) -> Result<()> {
        self.close_inspector(c)?;
        self.focus_app_first(c)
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

    #[command]
    /// Show the inspector.
    #[cfg(feature = "devtools")]
    pub fn show_inspector(&mut self, c: &mut dyn Context) -> Result<()> {
        let inspector = self.inspector_id(c)?;
        c.set_hidden(inspector, false)?;
        c.focus_first(FocusScope::Node(inspector))?;
        Ok(())
    }

    #[command]
    /// Toggle inspector visibility.
    #[cfg(feature = "devtools")]
    pub fn toggle_inspector(&mut self, c: &mut dyn Context) -> Result<()> {
        if self.close_inspector(c)? {
            return self.focus_app_first(c);
        }
        self.show_inspector(c)
    }

    #[command]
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

    #[command]
    /// Show the help modal with contextual bindings and commands.
    pub fn show_help(&mut self, c: &mut dyn Context) -> Result<()> {
        if self.help_is_open(c) {
            return Ok(());
        }

        let help = self.help_id(c)?;
        let list = Help::binding_list_id(c, help)?;
        let origin_focus = c.focused_node();
        // The tree is read before the modal opens: the help modal suspends
        // menus, so what they offer could no longer be read.
        let tree = HelpTree::capture(c, origin_focus)?;
        // Every open starts without a search, as it starts at the top.
        c.with_widget_mut(help, |help: &mut Help, context| help.close_search(context))?;
        let (previous_snapshot, previous_scroll) =
            c.with_widget_mut(list, |list: &mut BindingList, context| {
                let previous = list.replace_tree(Some(tree));
                let scroll = context.view().scroll;
                context.scroll(ScrollOp::To(Point::ZERO));
                Ok((previous, scroll))
            })?;

        let opened = c.open_modal(ModalOptions {
            owner: Self::overlay_owner(c, origin_focus),
            modal: help,
            initial_focus: list.into(),
            dim_target: Some(self.main_pane_id(c)?),
            bindings: ModalBindings::Framework {
                groups: &[HELP_BINDINGS],
                intents: &[],
            },
        });
        match opened {
            Ok(token) => self.help_token = Some(token),
            Err(error) => {
                c.with_widget_mut(list, |list: &mut BindingList, context| {
                    list.replace_tree(previous_snapshot);
                    context.scroll(ScrollOp::To(previous_scroll));
                    Ok(())
                })?;
                return Err(error);
            }
        }
        Ok(())
    }

    #[command]
    /// Hide the help modal.
    pub fn hide_help(&mut self, c: &mut dyn Context) -> Result<()> {
        let Some(token) = self.help_token else {
            return Ok(());
        };
        c.close_modal(token)
    }

    #[command]
    /// Clear the help search, or close help when no search is open.
    pub fn help_escape(&mut self, c: &mut dyn Context) -> Result<()> {
        let help = self.help_id(c)?;
        if !c.with_widget_mut(help, |help: &mut Help, context| help.clear_search(context))? {
            self.hide_help(c)?;
        }
        Ok(())
    }

    #[command]
    /// Toggle help modal visibility.
    pub fn toggle_help(&mut self, c: &mut dyn Context) -> Result<()> {
        if self.help_is_open(c) {
            self.hide_help(c)
        } else {
            self.show_help(c)
        }
    }

    #[command]
    /// Show the notice log: every notice the log keeps, newest first.
    pub fn show_notices(&mut self, c: &mut dyn Context) -> Result<()> {
        if self.notices_is_open(c) {
            return Ok(());
        }
        let panel: NodeId = c.get_slot::<NoticeLogSlot>(c.node_id())?.into();
        let list = NoticeLog::list_id(c, panel)?;
        let origin_focus = c.focused_node();
        NoticeLog::sync(c, panel)?;
        let previous_scroll =
            c.with_widget_mut(list, |_: &mut notice_log::NoticeList, context| {
                let scroll = context.view().scroll;
                context.scroll(ScrollOp::To(Point::ZERO));
                Ok(scroll)
            })?;
        let opened = c.open_modal(ModalOptions {
            owner: Self::overlay_owner(c, origin_focus),
            modal: panel,
            initial_focus: list.into(),
            dim_target: Some(self.main_pane_id(c)?),
            bindings: ModalBindings::Framework {
                groups: &[NOTICE_BINDINGS],
                intents: &[],
            },
        });
        match opened {
            Ok(token) => self.notices_token = Some(token),
            Err(error) => {
                c.with_widget_mut(list, |_: &mut notice_log::NoticeList, context| {
                    context.scroll(ScrollOp::To(previous_scroll));
                    Ok(())
                })?;
                return Err(error);
            }
        }
        // The ages advance while the panel shows.
        c.with_widget_mut(list, |_: &mut notice_log::NoticeList, context| {
            context.request_poll()
        })
    }

    #[command]
    /// Hide the notice log.
    pub fn hide_notices(&mut self, c: &mut dyn Context) -> Result<()> {
        let Some(token) = self.notices_token else {
            return Ok(());
        };
        c.close_modal(token)
    }

    #[command]
    /// Toggle the notice log.
    pub fn toggle_notices(&mut self, c: &mut dyn Context) -> Result<()> {
        if self.notices_is_open(c) {
            self.hide_notices(c)
        } else {
            self.show_notices(c)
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
                .create_detached(Container::row().with_name("main_pane").with_fill())?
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
            context.attach_slot(root_id, KEY_MAIN_PANE, main_pane)?;
            context.attach_slot(root_id, KEY_TOASTS, toasts)?;
            context.attach_slot(root_id, ModeHelpSlot::KEY, mode_help)?;
            context.attach_slot(root_id, NoticeLogSlot::KEY, notices)?;
            context.attach_slot(root_id, HelpSlot::KEY, help)?;
            context.set_hidden(mode_help, true)?;
            context.set_hidden(notices, true)?;
            context.set_hidden(help, true)?;

            #[cfg(feature = "devtools")]
            context.set_hidden(inspector, !inspector_at_start)?;
            context.set_layout_override(
                app_id,
                LayoutOverride::new().flex_horizontal(1).flex_vertical(1),
            )?;
            Ok(app_id)
        })
    }
}

impl Widget for Root {
    fn layout(&self) -> Layout {
        // Stack layout so the help modal overlays the main pane.
        Layout::fill().direction(Direction::Stack)
    }

    fn name(&self) -> NodeName {
        NodeName::convert("root")
    }
}

impl Register for Root {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        // Status-bar hints under the root follow the bindings.
        KeyHint::register(setup)?;
        setup.register_default_bindings(
            "root",
            &format!("{DEFAULT_BINDINGS}\n{DEVTOOLS_BINDINGS}"),
        )?;
        #[cfg(feature = "devtools")]
        Inspector::register(setup)?;
        Button::register(setup)?;
        // A transient mode's menu takes the menu styles.
        setup.widget_styles(menu::style_rules);
        setup.add_commands::<Help>()?;
        register_help_bindings(setup)?;
        register_notice_bindings(setup)?;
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

/// Show the keys of a transient mode while it waits, and hide them after.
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

/// One key a Root-owned panel admits: the key, its description, its action,
/// and whether help lists it.
type PanelKey = (&'static str, String, BindingAction, bool);

/// Return the scroll keys of a read-only panel whose rows are `item`s.
fn panel_scroll_keys(item: &str) -> Vec<PanelKey> {
    let key = |key, description: &str, intent: NavIntent| -> PanelKey {
        (
            key,
            description.to_string(),
            BindingAction::Intent(intent.into()),
            true,
        )
    };
    vec![
        key("Up", "Scroll up", NavIntent::Up),
        key("k", "Scroll up", NavIntent::Up),
        key("Down", "Scroll down", NavIntent::Down),
        key("j", "Scroll down", NavIntent::Down),
        key("PageUp", "Page up", NavIntent::PageUp),
        key("PageDown", "Page down", NavIntent::PageDown),
        key("Space", "Page down", NavIntent::PageDown),
        key("Home", &format!("First {item}"), NavIntent::First),
        key("g", &format!("First {item}"), NavIntent::First),
        key("End", &format!("Last {item}"), NavIntent::Last),
        key("G", &format!("Last {item}"), NavIntent::Last),
    ]
}

/// Bind `keys` in `group`, for the panel under `path`.
fn bind_panel_keys(
    setup: &mut Setup,
    group: FrameworkBindingGroup,
    path: &str,
    keys: Vec<PanelKey>,
) -> Result<()> {
    for (key, description, action, show_in_help) in keys {
        let mut options = BindingOptions::new(BindingTier::Framework(group), description)
            .with_path(path.parse()?)
            .with_phase(BindingPhase::BeforeWidget);
        if !show_in_help {
            options = options.hidden();
        }
        setup.bind(Key::parse_spec(key)?, options, action)?;
    }
    Ok(())
}

/// Register the Root-owned controls admitted by the help modal.
///
/// Esc and `/` act after the widget, so the search field takes them as text
/// and as its own cancel. While the field has the keyboard, the scroll keys
/// it does not use scroll the results instead.
fn register_help_bindings(setup: &mut Setup) -> Result<()> {
    let mut keys = panel_scroll_keys("binding");
    keys.push((
        "Ctrl+g",
        "Close help".into(),
        BindingAction::Command(Root::call_toggle_help()),
        false,
    ));
    bind_panel_keys(setup, HELP_BINDINGS, "/root/help/**/", keys)?;
    let after = [
        (
            "Esc",
            "Clear the search, or close help",
            BindingAction::Command(Root::call_help_escape()),
        ),
        (
            "/",
            "Search key bindings",
            BindingAction::Command(Help::call_start_search()),
        ),
    ];
    for (key, description, action) in after {
        bind_help_key(
            setup,
            key,
            "/root/help/**/",
            description,
            action,
            BindingPhase::AfterWidget,
        )?;
    }
    let field = format!("/root/help/**/{}/**/", help::SEARCH_NAME);
    let scroll = [
        ("Up", "Scroll up", Help::call_scroll_results(-1)),
        ("Down", "Scroll down", Help::call_scroll_results(1)),
        ("PageUp", "Page up", Help::call_page_results(-1)),
        ("PageDown", "Page down", Help::call_page_results(1)),
    ];
    for (key, description, call) in scroll {
        bind_help_key(
            setup,
            key,
            &field,
            description,
            BindingAction::Command(call),
            BindingPhase::BeforeWidget,
        )?;
    }
    Ok(())
}

/// Bind one key of the help modal's group under `path`.
fn bind_help_key(
    setup: &mut Setup,
    key: &str,
    path: &str,
    description: &str,
    action: BindingAction,
    phase: BindingPhase,
) -> Result<()> {
    setup.bind(
        Key::parse_spec(key)?,
        BindingOptions::new(BindingTier::Framework(HELP_BINDINGS), description)
            .with_path(path.parse()?)
            .with_phase(phase),
        action,
    )?;
    Ok(())
}

/// Register the Root-owned controls admitted by the notice log.
fn register_notice_bindings(setup: &mut Setup) -> Result<()> {
    let mut keys = panel_scroll_keys("notice");
    keys.push((
        "Esc",
        "Close the notice log".into(),
        BindingAction::Command(Root::call_hide_notices()),
        true,
    ));
    bind_panel_keys(setup, NOTICE_BINDINGS, "/root/notice_log/**/", keys)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell as LocalCell;

    use canopy::{
        CanopyBuilder, Context, EventOutcome, NodeName, ViewContext, Widget,
        commands::{CommandNode, CommandSpec, CommandStatus},
        error::Result,
        geom::{Line, Point, Size},
        input::{BindingSnapshot, BindingTier, Event, key},
        layout::Layout,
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

    impl Widget for App {
        fn name(&self) -> NodeName {
            NodeName::convert("app")
        }
    }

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

    impl Widget for FailingApp {
        fn name(&self) -> NodeName {
            NodeName::convert("failing_app")
        }
    }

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

    impl Widget for GatedApp {
        fn name(&self) -> NodeName {
            NodeName::convert("gated_app")
        }
    }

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
            canopy.bind("m", { description = "Menu" }, canopy.menu("things"))
            canopy.keymap({
                mode = "things",
                { key = "g", description = "Gated thing", action = command.gated_app.gated() },
                { key = "f", description = "Free thing", action = command.gated_app.free() },
            })
            "#,
        )?;
        harness.render()?;
        harness.key('m')?;
        let screen = harness.tbuf().lines().join("\n");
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
            .script(r#"canopy.bind("x", { description = "Fail" }, command.failing_app.fail())"#)?;
        harness.render()?;
        assert!(!harness.tbuf().contains_text("disk full"));

        harness.key('x')?;
        let lines = harness.tbuf().lines();
        // The card rests above the bottom row, so the app's footer shows.
        let row = lines
            .iter()
            .position(|line| line.contains("disk full"))
            .expect("the failure shows as a toast");
        assert_eq!(row, 2, "the toast rests above the bottom row: {lines:?}");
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
        let column =
            u32::try_from(lines[row].find("disk full").expect("the message")).expect("a column");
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
            context.set_layout_override(app_id, Layout::fill().direction(Direction::Row).into())?;
            context.set_layout_override(left, Layout::fill().into())?;
            context.set_layout_override(right, Layout::fill().into())?;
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
            canopy.bind("Ctrl+g", {
                path = "/root/**/",
                phase = "before_widget",
                tier = "global",
                description = "Show key bindings",
                show_in_help = false,
            }, command.root.toggle_help())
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

        canopy.eval_script("root.show_help()")?;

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
                canopy.bind(key, { description = "Extra binding" }, function() end)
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

        canopy.eval_script("root.show_help()")?;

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
            canopy.bind("x", { description = "Leak sentinel" }, function()
                canopy.enter_mode("leaked")
            end)
            local keys: {string} = { "b", "c", "d", "e", "f", "g", "h", "i", "j", "k",
                "l", "m", "n", "o", "p", "r", "s", "t", "u", "v", "w", "y", "z" }
            for _, key: string in keys do
                canopy.bind(key, { description = "Extra binding" }, function() end)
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
            "canopy.send_scroll(\"down\", {x}, {y}); canopy.send_click({x}, {y})"
        ))?;
        canopy.eval_script("canopy.send_click(1, 1)")?;
        canopy.render(&mut backend)?;
        assert_eq!(canopy.mode(), "");
        assert_eq!(APP_EVENTS.with(LocalCell::get), 0);

        send_key(&mut canopy, "ctrl-g")?;
        send_key(&mut canopy, "x")?;
        assert_eq!(canopy.mode(), "leaked");
        send_key(&mut canopy, "Q")?;
        assert_eq!(APP_EVENTS.with(LocalCell::get), 1);
        Ok(())
    }

    #[test]
    fn failed_outer_dispatch_keeps_help_close_retryable() -> Result<()> {
        let (mut canopy, _backend, left, _right) = setup_root_tree()?;
        canopy.eval_script("root.show_help()")?;
        let before = modal_snapshot(&mut canopy)?;
        let result = canopy.with_root_context(|context| {
            context.dispatch_exact(context.node_id(), &Root::call_hide_help())?;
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
        canopy.eval_script("root.hide_help()")?;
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

        assert!(canopy.eval_script("root.show_help()").is_err());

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

        canopy.eval_script("root.show_help()")?;
        let during = corner(&mut canopy)?;
        assert_eq!(during.ch, 'B', "help leaves the application visible");
        assert_ne!(
            (during.style.fg, during.style.bg),
            (before.style.fg, before.style.bg),
            "help dims the application"
        );

        canopy.eval_script("root.hide_help()")?;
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
            canopy.bind("o", { description = "Options" }, canopy.menu("options"))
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
    fn a_transient_mode_shows_its_keys_until_the_next_key() -> Result<()> {
        let (mut canopy, _backend, _left, _right) = setup_root_tree()?;
        install_help_trigger(&mut canopy)?;
        run_script(
            &mut canopy,
            r#"
            canopy.bind("a", { description = "Default key" }, function() end)
            canopy.bind("p", { description = "Pane keys" }, canopy.menu("panes"))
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
            -- The panel sits in the middle of the 60 by 14 screen, as every
            -- other modal panel does.
            local panel = assert(canopy.node_info(assert(canopy.find_node("**/mode_help/**/menu_list"))).rect)
            local middle_x = panel.x + panel.w / 2
            local middle_y = panel.y + panel.h / 2
            canopy.assert(math.abs(middle_x - 30) <= 1, "the panel should centre across: " .. middle_x)
            canopy.assert(math.abs(middle_y - 7) <= 1, "the panel should centre down: " .. middle_y)

            canopy.send_key("x")
            canopy.prepare()
            canopy.assert(canopy.mode() == "", "any key should end the mode")
            canopy.assert(
                canopy.screen_text():find("Equal widths") == nil,
                "the panel should hide when the mode ends"
            )

            canopy.send_key("p")
            canopy.send_key("ctrl-g")
            canopy.prepare()
            canopy.assert(
                canopy.screen_text():find("Equal widths") == nil,
                "contextual help should not show the panel"
            )
            canopy.send_key("ctrl-g")
            "#,
        )
    }

    #[test]
    fn a_transient_mode_with_more_keys_than_rows_scrolls() -> Result<()> {
        let (mut canopy, _backend, _left, _right) = setup_root_tree()?;
        run_script(
            &mut canopy,
            r#"
            canopy.bind("p", { description = "Pane keys" }, canopy.menu("panes"))
            local keys: any = { mode = "panes" }
            for key in ("abcdefghijklmnop"):gmatch(".") do
                table.insert(keys, { key = key, description = "Action " .. key, action = function() end })
            end
            canopy.keymap(keys)

            local function wheel_down()
                local panel = assert(canopy.node_info(assert(canopy.find_node("**/mode_help/**/menu_list"))).rect)
                for _ = 1, 10 do
                    canopy.send_scroll("down", panel.x + 2, panel.y + 2)
                end
                canopy.prepare()
            end

            canopy.send_key("p")
            canopy.prepare()
            canopy.assert(canopy.screen_text():find("Action a") ~= nil, "the panel opens at its top")
            canopy.assert(canopy.screen_text():find("Action p") == nil, "the last key is past the view")
            wheel_down()
            canopy.assert(canopy.mode() == "panes", "the wheel leaves the mode waiting")
            canopy.assert(canopy.screen_text():find("Action p") ~= nil, "the wheel scrolls to the last key")
            canopy.assert(canopy.screen_text():find("Action a") == nil, "the first key scrolls away")

            canopy.send_key("x")
            canopy.prepare()
            canopy.assert(canopy.mode() == "", "any other key ends the mode")
            canopy.send_key("p")
            canopy.prepare()
            canopy.assert(canopy.screen_text():find("Action a") ~= nil, "the panel opens again at its top")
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
            canopy.bind("o", { description = "Options" }, canopy.menu("options"))
            canopy.bind("x", {
                path = "/root/**/",
                tier = "global",
                description = "Global x",
            }, function() end)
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
                canopy.screen_text():find("shadowed", 1, true) == nil,
                "a key the global binding takes is not in the menu"
            )

            canopy.send_key("Enter")
            canopy.assert(
                canopy.node_info(assert(canopy.focused())).name == "binding_list",
                "enter gives the list the keyboard and keeps the query"
            )
            canopy.prepare()
            canopy.assert(canopy.screen_text():find("o h", 1, true) ~= nil, "the results stay")

            canopy.send_key("Esc")
            canopy.prepare()
            canopy.assert(
                canopy.available_bindings().framework_group == "root.help",
                "the first escape clears the search"
            )
            canopy.assert(canopy.screen_text():find("Options...", 1, true) ~= nil, "the list returns")
            canopy.send_key("Esc")
            canopy.assert(canopy.available_bindings().framework_group == nil, "the next escape closes help")
            canopy.assert(canopy.focused() == origin, "closing help restores focus")

            canopy.send_key("ctrl-g")
            canopy.send_key("/")
            canopy.send_key("q")
            canopy.send_key("ctrl-g")
            canopy.send_key("ctrl-g")
            canopy.prepare()
            canopy.assert(canopy.screen_text():find(" / ", 1, true) == nil, "help opens without a search")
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
            canopy.bind("o", { description = "Options" }, canopy.menu("options"))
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
            canopy.assert(canopy.mode() == "", "the last key should end the menus")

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
                canopy.screen_text():find("Options...", 1, true) ~= nil,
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
            canopy.assert(canopy.key_for(command.root.show_help()) == nil)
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
            context.open_modal(ModalOptions {
                owner: app,
                modal: right,
                initial_focus: right,
                dim_target: None,
                bindings: ModalBindings::Framework {
                    groups: &[DIALOG],
                    intents: &[],
                },
            })?;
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
        canopy
            .eval_script(r#"canopy.bind("z", { description = "Added later" }, function() end)"#)?;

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
