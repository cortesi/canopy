//! Registration before the application API is finalized.

use std::path::PathBuf;

use super::{Canopy, Hook, InterruptHook, MotionSettings};
use crate::{
    commands,
    core::{cursor::CursorLooks, inputmap},
    desktop::Desktop,
    error::{Error, Result},
    icon::{IconProvider, IconStyle},
    render::{Glyphs, RenderLimits},
    script::Fixture,
    style::{StyleRules, themes::Palette},
};

/// Per-type registration that runs before the application API is finalized.
///
/// An implementation registers what its type needs at runtime: commands,
/// default bindings, framework bindings, intents, fixtures, and mode
/// hooks. It never touches the widget tree; widgets are built during assembly.
/// A composite type registers the types it mounts by calling their
/// implementations.
pub trait Register {
    /// Register this type's commands, bindings, and resources.
    fn register(setup: &mut Setup) -> Result<()>;
}

/// Registration handle for an application that is not yet finalized.
///
/// [`CanopyBuilder::configure`](super::CanopyBuilder::configure) passes this
/// handle. It owns every operation that extends the command, binding, and
/// script surface. The builder finalizes the API after the configure callbacks
/// return, so none of this can change at runtime. The style map set here is
/// the initial theme; the running application can replace it.
pub struct Setup {
    /// Application under registration.
    canopy: Canopy,
}

impl Setup {
    /// Start registration for an empty application.
    pub(super) fn new() -> Self {
        Self {
            canopy: Canopy::empty(),
        }
    }

    /// Mount trusted script roots, finalize the API, and return the
    /// application.
    pub(super) fn finalize(
        mut self,
        user_root: Option<PathBuf>,
        project_root: Option<PathBuf>,
    ) -> Result<Canopy> {
        if let Some(root) = user_root {
            self.canopy.script.module_roots.set_user_root(root);
        }
        if let Some(root) = project_root {
            self.canopy.script.module_roots.set_project_root(root);
        }
        self.canopy.finalize_api()?;
        Ok(self.canopy)
    }

    /// Register the commands of a widget type under its owner name.
    ///
    /// Every node of this type then takes the commands, whatever the node is
    /// called. A node of a type that is not registered takes none, so an
    /// application registers each type of a generic widget that it mounts, such
    /// as `Selector<String>` and `Selector<Theme>`. They share the names of
    /// their commands, and a call runs the command of the type of the node that
    /// it reaches.
    ///
    /// Registering a type again is a no-op. Two types that share a command must
    /// agree on its owner, name, parameters, result, and documentation. A
    /// conflict is an error and registers nothing.
    pub fn add_commands<T: commands::CommandNode + 'static>(&mut self) -> Result<()> {
        Ok(self.canopy.core.commands.add::<T>()?)
    }

    /// Register a Luau script as the default bindings for a command owner.
    ///
    /// Scripts reach it as `<owner>.default_bindings()`. Registering the same
    /// source again is a no-op; different source for the same owner is an
    /// error. Canopy itself registers the owner `nav`, whose script binds the
    /// shared navigation keys.
    pub fn register_default_bindings(&mut self, owner: &str, script: &str) -> Result<()> {
        if self
            .canopy
            .core
            .commands
            .iter()
            .any(|(_, spec)| spec.owner == owner && spec.name == "default_bindings")
        {
            return Err(Error::Invalid(format!(
                "owner {owner} already defines a command named default_bindings"
            )));
        }
        self.canopy.script.register_default_bindings(owner, script)
    }

    /// Register the default configuration, which scripts run as
    /// `canopy.default_config()`.
    ///
    /// The source defines `setup()`, as a startup script does, and an error in
    /// it fails the build. Registration alone runs nothing: the configuration
    /// of the user calls it, and then changes what it bound. Registering the
    /// same source again is a no-op, and a different one is an error.
    pub fn register_default_config(&mut self, source: &str) -> Result<()> {
        self.canopy.script.register_default_config(source)
    }

    /// Register an application startup script.
    ///
    /// Startup scripts define a `setup()` global and run during the first
    /// frame preparation, before the user and project `init.luau` modules.
    pub fn register_startup_script(&mut self, name: &str, source: &str) -> Result<()> {
        self.canopy.script.register_startup_script(name, source)
    }

    /// Register a named fixture available to headless and live automation.
    pub fn register_fixture(&mut self, fixture: Fixture) -> Result<()> {
        self.canopy.script.register_fixture(fixture)
    }

    /// Register one bindable intent.
    ///
    /// The catalog carries names and descriptions; widgets decide whether
    /// they consume an intent. A widget type registers each intent it
    /// implements from its `Register` impl. Registering the same intent again
    /// is harmless. A different description for the same name, and the name of
    /// a built-in navigation intent, are errors.
    pub fn register_intent(&mut self, spec: inputmap::IntentSpec) -> Result<()> {
        self.canopy.core.input_map.register_intent(spec)
    }

    /// Register a hook that runs against the root context before the next
    /// frame whenever the mode stack has changed.
    ///
    /// Registering a name again replaces its hook. Hooks run in name order.
    pub fn register_mode_hook(&mut self, name: &'static str, hook: Hook) {
        self.canopy.mode_hooks.insert(name, hook);
    }

    /// Register a hook that runs against the root context before the next
    /// frame whenever the key that reaches an action can have changed: after a
    /// change of a binding, the mode stack, the focus, or the open modal.
    ///
    /// Widgets that name keys, such as status-bar hints, resync here.
    /// Registering a name again replaces its hook. Hooks run in name order.
    pub fn register_binding_hook(&mut self, name: &'static str, hook: Hook) {
        self.canopy.binding_hooks.insert(name, hook);
    }

    /// Register a hook that runs against the root context before the next
    /// frame whenever the notice log changes: after a notice is recorded, and
    /// when a toast ends early. A toast that ends on its time changes nothing
    /// here; its widget polls the clock.
    ///
    /// A hook reads the notices with `ViewContext::notice_log`. Registering a
    /// name again replaces its hook. Hooks run in name order.
    pub fn register_notice_hook(&mut self, name: &'static str, hook: Hook) {
        self.canopy.notice_hooks.insert(name, hook);
    }

    /// Install one binding for `input`.
    ///
    /// The tier in `options` decides the semantics. A framework tier
    /// ([`BindingTier::Framework`](inputmap::BindingTier::Framework)) names the
    /// group the binding joins; registering the same binding again is a no-op,
    /// and a different binding for the same group, input, and path is an
    /// error. An application tier replaces any binding with the same tier,
    /// input, and path. A command call without a target resolves from the node
    /// where the binding wins. An intent must already be registered with
    /// [`Self::register_intent`].
    pub fn bind(
        &mut self,
        input: impl Into<inputmap::InputSpec>,
        options: inputmap::BindingOptions,
        target: inputmap::BindingAction,
    ) -> Result<inputmap::BindingId> {
        let (id, removed) = self
            .canopy
            .core
            .input_map
            .bind(input.into(), options, target)?;
        self.canopy.release_removed_bindings(removed);
        Ok(id)
    }

    /// Start a table of framework keys.
    ///
    /// A modal that admits `group` offers the keys on the nodes that `path`
    /// selects. Nothing is installed until
    /// [`KeyTable::bind`](inputmap::KeyTable::bind). A widget type that runs in
    /// modals installs its tables from its [`Register`] implementation. A
    /// binding with other options, such as one that help hides, takes
    /// [`Self::bind`].
    pub fn keys(
        &mut self,
        group: inputmap::FrameworkBindingGroup,
        path: &str,
    ) -> inputmap::KeyTable<'_> {
        inputmap::KeyTable::new(&mut self.canopy.core.input_map, group, path)
    }

    /// Replace the limits on the visible render target.
    pub fn set_render_limits(&mut self, limits: RenderLimits) {
        self.canopy.frame.render_limits = limits;
    }

    /// Start with the theme `palette`.
    pub fn set_theme(&mut self, palette: Palette) {
        self.canopy.set_theme(palette);
    }

    /// Add cursor looks derived from the active palette.
    ///
    /// The rules apply over the theme's built-in looks now and again after
    /// every theme switch.
    pub fn cursor_looks(&mut self, rules: impl Fn(&Palette, &mut CursorLooks) + 'static) {
        self.canopy.add_cursor_rules(Box::new(rules));
    }

    /// Let `hook` take Ctrl+C before the terminal adapter exits on it.
    ///
    /// Under `InterruptPolicy::Exit130`, the adapter offers each Ctrl+C to the
    /// hook before any widget, dialog, or binding sees it. The hook returns
    /// `true` when it took the interrupt, for example to stop running work,
    /// and `false` to let the adapter exit. The emergency exit key never
    /// reaches the hook.
    pub fn on_interrupt(&mut self, hook: InterruptHook) {
        self.canopy.interrupt_hook = Some(hook);
    }

    /// Send copies and URLs to `desktop`, in place of the stock service.
    ///
    /// The runtime calls it in every launch mode, headless runs included, and
    /// passes it each URL unchecked.
    pub fn set_desktop(&mut self, desktop: impl Desktop + 'static) {
        self.canopy.core.desktop.set_service(Box::new(desktop));
    }

    /// Replace the motion settings.
    pub fn set_motion(&mut self, settings: MotionSettings) {
        self.canopy.set_motion(settings);
    }

    /// Set the block mosaic characters that the terminal draws well.
    pub fn set_glyphs(&mut self, glyphs: Glyphs) {
        self.canopy.set_glyphs(glyphs);
    }

    /// Install an icon provider for native Kitty image icons.
    pub fn set_icon_provider(&mut self, provider: Option<Box<dyn IconProvider>>) {
        self.canopy.set_icon_provider(provider);
    }

    /// Install a default icon provider only if no provider has been installed
    /// yet, so an application's explicit provider always takes precedence.
    pub fn set_default_icon_provider(&mut self, provider: Box<dyn IconProvider>) {
        if self.canopy.icon_provider.is_none() {
            self.canopy.set_icon_provider(Some(provider));
        }
    }

    /// Set the initial session-wide icon rasterization defaults.
    pub fn set_icon_style(&mut self, style: IconStyle) {
        self.canopy.set_icon_style(style);
    }

    /// Enable or disable native image icons for this session.
    pub fn set_icons_enabled(&mut self, enabled: bool) {
        self.canopy.set_icons_enabled(enabled);
    }

    /// Add style rules derived from the active palette.
    ///
    /// The rules apply over the theme's shared set now and again after every
    /// theme switch, so a widget crate styles its own paths in any theme.
    pub fn widget_styles(&mut self, rules: impl Fn(&Palette, StyleRules<'_>) + 'static) {
        self.canopy.add_widget_styles(Box::new(rules));
    }
}
