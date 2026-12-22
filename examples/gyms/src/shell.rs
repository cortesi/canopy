//! Common viewport selector and footer for every gym.

use canopy::{
    Context, Mount, Register, Setup, TypedId, Widget, derive_commands,
    error::{Error, Result},
    input::{
        BindingAction, BindingOptions, BindingPhase, BindingTier, FrameworkBindingGroup,
        ModalOptions, ModalSession, NavIntent, Opened, key::Key,
    },
    layout::{Direction, Layout, LayoutOverride},
};
use canopy_widgets::{Container, Dialog, KeyHint, Root, Selector, StatusBar, Text};

use crate::{HELP_LABEL, flex_row};

/// Keys admitted only while the view selector is open.
const VIEW_BINDINGS: FrameworkBindingGroup = FrameworkBindingGroup::new("gyms.view");
/// The presets cap the whole tree, as a smaller terminal would.
const VIEW_LABELS: [&str; 3] = [
    "Full · terminal size",
    "Narrow · up to 40 columns",
    "Short · up to 12 rows",
];

/// A demo and its footer, constrained together by the chosen view preset.
///
/// The shell mounts once: its first mount takes the demo, so a later mount
/// fails with an error that says so.
pub struct DemoShell {
    /// The demo, until its first mount takes it, and the mounted nodes.
    mount: Mount<Option<Box<dyn Widget>>, Parts>,
    /// Name displayed in the footer.
    status: String,
    /// Index of the current preset in the selector.
    view: usize,
    /// The modal of the selector.
    modal: ModalSession,
}

/// The nodes that the shell builds.
struct Parts {
    /// Demo and footer, dimmed together behind the selector.
    content: TypedId<Container>,
    /// The selector dialog and its body, built when the selector first
    /// opens.
    selector: Option<(TypedId<Dialog>, TypedId<Selector<&'static str>>)>,
}

#[derive_commands]
impl DemoShell {
    /// Wrap any gym in the shared controls.
    pub(crate) fn new(app: impl Widget + 'static) -> Self {
        Self {
            status: app.name().to_string(),
            mount: Mount::new(Some(Box::new(app))),
            view: 0,
            modal: ModalSession::new(),
        }
    }

    /// Choose the dimensions of the entire gym.
    #[command]
    pub fn choose_view(&mut self, c: &mut dyn Context) -> Result<()> {
        if self.modal.is_open(c) {
            return self.close_view(c);
        }
        // An inspector or help panel retains its own modal controls.
        if !c.modal_admits(c.node_id()) {
            return Ok(());
        }
        let parts = self.mount.mounted_mut()?;
        let content = parts.content;
        let (dialog, selector) = match parts.selector {
            Some(nodes) => nodes,
            None => {
                let parent = c.node_id();
                let nodes = Dialog::new().with_title("Gym view").add(
                    c,
                    parent,
                    Selector::new(VIEW_LABELS.to_vec()).with_label("Gym view"),
                )?;
                c.set_hidden(nodes.0, true)?;
                parts.selector = Some(nodes);
                nodes
            }
        };
        c.update(selector, |selector: &mut Selector<&'static str>| {
            selector.set_items(VIEW_LABELS.to_vec(), Some(self.view))
        })?;
        let options = ModalOptions::new(c.node_id(), dialog, selector)
            .with_dim_target(content)
            .with_groups([VIEW_BINDINGS]);
        match self.modal.open(c, options, ())? {
            Opened::Now | Opened::Already => Ok(()),
            Opened::Closing => Err(Error::ModalClosing),
        }
    }

    /// Apply the selected preset and restore the gym's previous focus.
    #[command]
    pub fn accept_view(&mut self, c: &mut dyn Context) -> Result<()> {
        let Some((_, selector)) = self.mount.mounted()?.selector else {
            return Ok(());
        };
        let selected = c.update(selector, |selector: &mut Selector<&'static str>| {
            selector.selected_index()
        })?;
        let Some(view) = selected else {
            return Ok(());
        };
        self.view = view;
        // The cap sits on the root, so help, notices, and modals such as
        // inspectors share the simulated terminal with the gym.
        let cap = match self.view {
            1 => LayoutOverride::new().max_width(40),
            2 => LayoutOverride::new().max_height(12),
            _ => LayoutOverride::new(),
        };
        c.set_layout_override(c.root_id(), cap)?;
        self.close_view(c)
    }

    /// Dismiss the selector without changing the view.
    #[command]
    pub fn close_view(&self, c: &mut dyn Context) -> Result<()> {
        self.modal.close(c)?;
        Ok(())
    }
}

impl Widget for DemoShell {
    fn layout(&self) -> Layout {
        Layout::fill().direction(Direction::Stack)
    }

    fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
        let status = self.status.clone();
        self.mount.mount(|app| {
            let app = app
                .take()
                .ok_or_else(|| Error::Internal("the demo mounted once already".into()))?;
            let content = c.add_child(c.node_id(), Container::column().named("gym_content"))?;
            let node = c.create_detached_boxed(app)?;
            c.attach(content, node)?;
            c.set_layout_override(node, flex_row(1))?;
            c.add_child(
                content,
                StatusBar::new()
                    .with_left(Text::new(status))
                    .with_right(KeyHint::for_command(Root::call_toggle_help(), HELP_LABEL)),
            )?;
            Ok(Parts {
                content,
                selector: None,
            })
        })
    }

    fn on_unmount(&mut self, _c: &mut dyn Context) {
        self.mount.unmount();
    }
}

impl Register for DemoShell {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        setup.bind(
            Key::parse_spec("Ctrl+l")?,
            BindingOptions::new(BindingTier::Global, "Choose gym view")
                .with_path("/root/**/".parse()?)
                .with_phase(BindingPhase::BeforeWidget),
            BindingAction::Command(Self::call_choose_view()),
        )?;
        let nav = |intent: NavIntent| BindingAction::Intent(intent.into());
        let keys = [
            ("Up", "Previous view", nav(NavIntent::Up)),
            ("k", "Previous view", nav(NavIntent::Up)),
            ("Down", "Next view", nav(NavIntent::Down)),
            ("j", "Next view", nav(NavIntent::Down)),
            ("Home", "First view", nav(NavIntent::First)),
            ("End", "Last view", nav(NavIntent::Last)),
            (
                "Enter",
                "Use view",
                BindingAction::Command(Self::call_accept_view()),
            ),
            (
                "Esc",
                "Cancel",
                BindingAction::Command(Self::call_close_view()),
            ),
            (
                "Ctrl+l",
                "Close view selector",
                BindingAction::Command(Self::call_close_view()),
            ),
        ];
        for (key, description, action) in keys {
            setup.bind(
                Key::parse_spec(key)?,
                BindingOptions::new(BindingTier::Framework(VIEW_BINDINGS), description)
                    .with_path("**/".parse()?)
                    .with_phase(BindingPhase::BeforeWidget),
                action,
            )?;
        }
        Ok(())
    }
}
