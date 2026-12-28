//! The `options` command owner, which wraps the application and opens the
//! options panel.

use std::{iter, marker::PhantomData, mem, rc::Rc, result::Result as StdResult, time::Duration};

use canopy::{
    Context, Mount, NodeId, Register, Setup, TypedId, ViewContext, Widget,
    commands::ArgValue,
    derive_commands,
    error::{Error, Result},
    input::{ModalOptions, ModalSession, Opened},
    layout::Layout,
    runtime::{NoticePost, PollLifetime},
};
use canopy_widgets::menu;

use crate::{
    file::Scope,
    model::{Kind, Leaf, OptionGroup, Value},
    panel::{self, OptionsPanel},
    path::{AnyPath, GroupPath, LeafPath},
    store::{Backend, Cleared, LeafStep, Saved, Source, Store, StoreError, value_notice},
};

/// What `options.save` and `options.clear` return for a change that waits
/// for a notification round.
const DEFERRED: &str = "deferred";

/// Builds the application child when the widget mounts.
type PendingApp = Box<dyn FnOnce(&mut dyn Context, NodeId) -> Result<NodeId>>;

/// The `options` command owner, for the options of the root group `T`.
///
/// The commands take the paths of `T` alone, so the type check of a script
/// finds a wrong path.
///
/// The widget wraps the application, so that a binding anywhere in the
/// application finds the `options` commands. It also owns the options panel,
/// which it opens as a modal over the application.
///
/// The widget mounts once: its first mount takes the application, so a
/// later mount, also after a failed one, fails with an error that says so.
pub struct Options<T> {
    /// The store, whose root group is `T`.
    backend: Rc<dyn Backend>,
    /// The root group, whose paths the commands take.
    root: PhantomData<fn() -> T>,
    /// The application, until it mounts, and the nodes the mount built.
    mount: Mount<Option<PendingApp>, Parts>,
    /// The modal of the panel.
    panel: ModalSession,
    /// Whether the store heard that the panel opened, and not yet that it
    /// closed.
    told: bool,
}

/// The nodes that the options widget builds as it mounts.
struct Parts {
    /// The application node.
    app: NodeId,
    /// The panel, in the overlay layer.
    panel: TypedId<OptionsPanel>,
}

#[derive_commands]
#[allow(
    clippy::needless_pass_by_value,
    reason = "command arguments are owned values"
)]
impl<T: OptionGroup> Options<T> {
    /// Wrap `app`, and own the options of `store`.
    pub fn new<W>(store: &Store<T>, app: W) -> Self
    where
        T: Send + Sync,
        W: Widget + 'static,
    {
        Self {
            backend: store.backend(),
            root: PhantomData,
            mount: Mount::new(Some(Box::new(move |context, parent| {
                Ok(context.add_child(parent, app)?.into())
            }))),
            panel: ModalSession::new(),
            told: false,
        }
    }

    /// Tell the store that the panel closed, for any reason: a close, or
    /// retirement with another modal that it opened over. The store hears of
    /// each close once, and wakes the followers that mounted while the panel
    /// was open.
    fn reconcile(&mut self, context: &dyn ViewContext) -> Result<()> {
        if self.told && self.panel.can_open(context) {
            self.told = false;
            self.backend.panel_closed()?;
        }
        Ok(())
    }

    /// Return the leaf at `path`.
    fn leaf(&self, path: &LeafPath<T>) -> Result<Leaf> {
        let path = path.as_str();
        self.backend
            .schema()
            .leaf(path)
            .cloned()
            .ok_or_else(|| Error::Internal(format!("the store has no option {path}")))
    }

    /// Return the leaf at `path`, and `value` as a value for it.
    fn leaf_value(&self, path: &LeafPath<T>, value: &ArgValue) -> Result<(Leaf, Value)> {
        let leaf = self.leaf(path)?;
        let value = from_arg(&leaf, value)
            .map_err(|reason| Error::Invalid(format!("{}: {reason}", path.as_str())))?;
        Ok((leaf, value))
    }

    /// Write a live value to the leaf `leaf` at `path`, and show a toast that
    /// names it.
    fn write(
        &self,
        context: &mut dyn Context,
        path: &LeafPath<T>,
        leaf: &Leaf,
        value: Value,
    ) -> Result<()> {
        let written = self.backend.set(context, path.as_str(), value)?;
        let shown = written.map_err(store_error)?;
        context.notify(NoticePost::info(value_notice(leaf, &shown)))
    }

    /// Step the leaf `leaf` at `path`, and show a toast that names its new
    /// value. A step that waits for a notification round posts its own.
    fn step(
        &self,
        context: &mut dyn Context,
        path: &LeafPath<T>,
        leaf: &Leaf,
        step: LeafStep,
    ) -> Result<()> {
        let stepped = self.backend.step(context, path.as_str(), step)?;
        match stepped.map_err(store_error)? {
            Some(shown) => context.notify(NoticePost::info(value_notice(leaf, &shown))),
            None => Ok(()),
        }
    }

    /// Return the current value of an option.
    /// @param path The dotted path of the option, such as `listing.hidden`.
    /// @return The value: a bool, an integer, a string, a list of strings, or
    /// nil for an unset option.
    #[command]
    #[must_use]
    pub fn get(&self, path: LeafPath<T>) -> ArgValue {
        to_arg(&self.backend.get(path.as_str()).unwrap_or(Value::Unset))
    }

    /// Set the live value of an option for this run.
    /// @param path The dotted path of the option.
    /// @param value The new value.
    #[command]
    pub fn set(
        &mut self,
        context: &mut dyn Context,
        path: LeafPath<T>,
        value: ArgValue,
    ) -> Result<()> {
        let (leaf, value) = self.leaf_value(&path, &value)?;
        self.write(context, &path, &leaf, value)
    }

    /// Set the default of an option, below the option files. A
    /// configuration script calls this in `setup()`.
    /// @param path The dotted path of the option.
    /// @param value The new default.
    #[command]
    pub fn set_default(
        &mut self,
        context: &mut dyn Context,
        path: LeafPath<T>,
        value: ArgValue,
    ) -> Result<()> {
        let (_, value) = self.leaf_value(&path, &value)?;
        self.backend
            .set_default(context, path.as_str(), value)?
            .map_err(store_error)
    }

    /// Toggle a bool option. A toggle that a subscriber of a change makes
    /// waits until the change's subscribers have run.
    /// @param path The dotted path of the option.
    #[command]
    pub fn toggle(&mut self, context: &mut dyn Context, path: LeafPath<T>) -> Result<()> {
        let leaf = self.leaf(&path)?;
        if leaf.kind != Kind::Bool {
            return Err(Error::Invalid(format!(
                "{} is {}, not a bool",
                path.as_str(),
                leaf.kind.a_name()
            )));
        }
        // An unset optional bool reads as off.
        let step = |current: &Value| Value::Bool(*current != Value::Bool(true));
        self.step(context, &path, &leaf, Box::new(step))
    }

    /// Move a choice to a later or earlier variant, wrapping at the ends, or
    /// step an integer. A step that a subscriber of a change makes waits until
    /// the change's subscribers have run.
    /// @param path The dotted path of the option.
    /// @param delta The number of variants or steps, 1 if not given.
    #[command]
    pub fn cycle(
        &mut self,
        context: &mut dyn Context,
        path: LeafPath<T>,
        delta: Option<i64>,
    ) -> Result<()> {
        let leaf = self.leaf(&path)?;
        let delta = delta.unwrap_or(1);
        let current = self.backend.get(path.as_str()).unwrap_or(Value::Unset);
        if step_value(&leaf, &current, delta).is_none() {
            return Err(Error::Invalid(format!(
                "{} is {}, which does not cycle",
                path.as_str(),
                leaf.kind.a_name()
            )));
        }
        let stepped = leaf.clone();
        let step = move |current: &Value| {
            step_value(&stepped, current, delta).unwrap_or_else(|| current.clone())
        };
        self.step(context, &path, &leaf, Box::new(step))
    }

    /// Remove the live value of an option, or of every option, so it has its
    /// saved value again.
    /// @param path The dotted path of an option or a group. Every option
    /// reverts if not given.
    #[command]
    pub fn revert(&mut self, context: &mut dyn Context, path: Option<AnyPath<T>>) -> Result<()> {
        self.backend
            .revert(context, path.as_ref().map(AnyPath::as_str))
    }

    /// Remove an option from the nearest option file that sets it. A clear
    /// that a subscriber of a change makes waits until the change's
    /// subscribers have run, and posts its outcome as a notice.
    /// @param path The dotted path of the option.
    /// @return The file that changed, nil if no file sets the option, or
    /// "deferred" for a clear that waits.
    #[command]
    pub fn clear(
        &mut self,
        context: &mut dyn Context,
        path: LeafPath<T>,
    ) -> Result<Option<String>> {
        let cleared = self.backend.clear(context, path.as_str())?;
        Ok(match cleared.map_err(store_error)? {
            Cleared::Done(file) => file.map(|file| file.display().to_string()),
            Cleared::Deferred => Some(DEFERRED.to_string()),
        })
    }

    /// Save the live values to the global or the local option file. A save
    /// that a subscriber of a change makes waits until the change's
    /// subscribers have run, and posts its outcome as a notice.
    /// @param scope The file to save to.
    /// @return The file that the save wrote, nil if there was nothing to
    /// save, or "deferred" for a save that waits.
    #[command]
    pub fn save(&mut self, context: &mut dyn Context, scope: Scope) -> Result<Option<String>> {
        let saved = self.backend.save(context, scope)?;
        Ok(match saved.map_err(store_error)? {
            Saved::Written(file) => Some(file.display().to_string()),
            Saved::Nothing => None,
            Saved::Deferred => Some(DEFERRED.to_string()),
        })
    }

    /// Return the layer that sets the value of an option.
    /// @param path The dotted path of the option.
    /// @return "default", "live", or the path of an option file.
    #[command]
    #[must_use]
    pub fn source(&self, path: LeafPath<T>) -> String {
        self.backend.source(path.as_str()).to_string()
    }

    /// Open the options panel.
    /// @param path A group to open at, the root if not given.
    /// @param quick Whether a change closes the panel. A set, an order, or a
    /// list closes it as the user leaves its level.
    #[command(label = "Open options")]
    pub fn open(
        &mut self,
        context: &mut dyn Context,
        path: Option<GroupPath<T>>,
        quick: Option<bool>,
    ) -> Result<()> {
        self.reconcile(context)?;
        let &Parts { app, panel } = self.mount.mounted()?;
        let group = path.as_ref().map_or("", GroupPath::as_str);
        let on_close = Self::callback_close(context);
        let body = context.with_widget_mut(panel, |panel: &mut OptionsPanel, context| {
            panel.reset(context, on_close, group, quick.unwrap_or(false))
        })?;
        // The panel can open over another modal, such as an inspector, and
        // closes with it.
        let options = ModalOptions::new(context.overlay_owner(), panel, body)
            .with_dim_target(app)
            .with_groups(panel::BINDING_GROUPS);
        match self.panel.open(context, options, ())? {
            Opened::Now => {}
            // An open panel shows the new group in place.
            Opened::Already => return context.set_focus(body).map(drop),
            Opened::Closing => return Err(Error::ModalClosing),
        }
        // The poll notes the end of the modal, also when it ends with the
        // modal it opened over. The widgets that wait for the close poll in
        // the same turn, and the store wakes those that mount meanwhile as
        // the poll notes the end.
        let own = context.wake_handle(PollLifetime::Node)?;
        self.told = true;
        let wakes = iter::once(own).chain(self.backend.panel_opened());
        if let Some(token) = self.panel.token(context) {
            for wake in wakes {
                context.wake_on_modal_close(token, wake)?;
            }
        }
        Ok(())
    }

    /// Close the options panel.
    #[command]
    pub fn close(&self, context: &mut dyn Context) -> Result<()> {
        // The panel reads closed at once, and the widget's poll notes the end
        // of its modal once the close commits.
        self.panel.close(context)?;
        Ok(())
    }

    /// Return whether the options panel is open.
    #[command]
    #[must_use]
    pub fn is_open(&self, context: &dyn ViewContext) -> bool {
        self.panel.is_open(context)
    }
}

impl<T: OptionGroup> Widget for Options<T> {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn on_mount(&mut self, context: &mut dyn Context) -> Result<()> {
        let backend = Rc::clone(&self.backend);
        self.mount.mount(|app| {
            // The application is one value, which its first mount takes.
            if app.is_none() {
                return Err(Error::Invalid(
                    "the options host's application mounted once already".into(),
                ));
            }
            // The panel goes first, so a panel that fails leaves the
            // application to a later mount.
            let panel = context.add_modal(OptionsPanel::new(backend))?;
            let build = app.take().expect("checked above");
            let host = context.node_id();
            let app = build(context, host)?;
            Ok(Parts { app, panel })
        })?;
        context.request_poll()
    }

    fn on_unmount(&mut self, _context: &mut dyn Context) {
        self.mount.unmount();
        // The panel's modal retires with its owner, so the store hears the
        // close here. Only a poisoned wake registry fails, after a panic.
        if mem::take(&mut self.told) {
            self.backend.panel_closed().ok();
        }
    }

    fn poll(&mut self, context: &mut dyn Context) -> Result<Option<Duration>> {
        self.reconcile(context)?;
        for warning in self.backend.take_warnings() {
            context.notify(NoticePost::warning(warning))?;
        }
        Ok(None)
    }

    fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
        false
    }
}

impl<T: OptionGroup> Register for Options<T> {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        setup.widget_styles(menu::style_rules);
        panel::register(setup)
    }
}

/// Convert a store error into a command error. A file that fails is a failure
/// of the application, and each other error refuses the request.
fn store_error(error: StoreError) -> Error {
    match error {
        StoreError::File(_) => Error::app(error),
        StoreError::Set { .. } | StoreError::NoFile(_) => Error::Invalid(error.to_string()),
    }
}

/// Convert a value into a script value.
#[must_use]
pub fn to_arg(value: &Value) -> ArgValue {
    match value {
        Value::Bool(value) => ArgValue::Bool(*value),
        Value::Int(value) => ArgValue::Int(*value),
        Value::Text(text) | Value::Choice(text) => ArgValue::String(text.clone()),
        Value::Set(items) | Value::List(items) => ArgValue::Array(
            items
                .iter()
                .map(|item| ArgValue::String(item.clone()))
                .collect(),
        ),
        Value::Unset => ArgValue::Null,
    }
}

/// Convert a script value into a value for `leaf`.
pub fn from_arg(leaf: &Leaf, value: &ArgValue) -> StdResult<Value, String> {
    let mismatch = || format!("expected {}, got {value:?}", leaf.kind.a_name());
    if matches!(value, ArgValue::Null) {
        return if leaf.optional {
            Ok(Value::Unset)
        } else {
            Err(mismatch())
        };
    }
    match &leaf.kind {
        Kind::Bool => match value {
            ArgValue::Bool(value) => Ok(Value::Bool(*value)),
            _ => Err(mismatch()),
        },
        Kind::Int { .. } => match value {
            ArgValue::Int(value) => Ok(Value::Int(*value)),
            ArgValue::UInt(value) => i64::try_from(*value)
                .map(Value::Int)
                .map_err(|_| mismatch()),
            ArgValue::Float(value) if value.fract() == 0.0 && value.abs() < 9.0e15 =>
            {
                #[allow(
                    clippy::cast_possible_truncation,
                    reason = "the guard keeps the value whole and in the range of i64"
                )]
                Ok(Value::Int(*value as i64))
            }
            _ => Err(mismatch()),
        },
        Kind::Text => match value {
            ArgValue::String(text) => Ok(Value::Text(text.clone())),
            _ => Err(mismatch()),
        },
        Kind::Choice(_) => match value {
            ArgValue::String(text) => Ok(Value::Choice(text.clone())),
            _ => Err(mismatch()),
        },
        Kind::Set(_) | Kind::Order(_) | Kind::List => {
            // An empty Luau table carries no shape, so it arrives as a map.
            let items = match value {
                ArgValue::Array(items) => items.as_slice(),
                ArgValue::Map(map) if map.is_empty() => &[],
                _ => return Err(mismatch()),
            };
            let items = items
                .iter()
                .map(|item| match item {
                    ArgValue::String(text) => Ok(text.clone()),
                    _ => Err(mismatch()),
                })
                .collect::<StdResult<Vec<_>, _>>()?;
            Ok(if matches!(leaf.kind, Kind::Set(_)) {
                Value::Set(items)
            } else {
                Value::List(items)
            })
        }
    }
}

/// Return the value of a choice `delta` variants on, or of an integer
/// `delta` steps on.
#[must_use]
pub fn step_value(leaf: &Leaf, current: &Value, delta: i64) -> Option<Value> {
    match (&leaf.kind, current) {
        // An unset optional starts at its first variant or its lowest value.
        (Kind::Choice(variants), Value::Unset) => variants
            .first()
            .map(|variant| Value::Choice(variant.name.to_string())),
        (Kind::Int { min, .. }, Value::Unset) => Some(Value::Int(*min)),
        (Kind::Choice(variants), Value::Choice(name)) => {
            let count = i64::try_from(variants.len()).ok()?;
            let index = variants.iter().position(|variant| variant.name == name)?;
            // The remainder of the delta keeps the sum in range.
            let next = (i64::try_from(index).ok()? + delta.rem_euclid(count)) % count;
            Some(Value::Choice(
                variants[usize::try_from(next).ok()?].name.to_string(),
            ))
        }
        (Kind::Int { min, max, step }, Value::Int(value)) => Some(Value::Int(
            value
                .saturating_add(step.saturating_mul(delta))
                .max(*min)
                .min(*max),
        )),
        _ => None,
    }
}

/// Return the text that shows the value of `leaf`.
#[must_use]
pub fn display_value(leaf: &Leaf, value: &Value) -> String {
    let label_of = |name: &str| {
        leaf.kind
            .variants()
            .iter()
            .find(|variant| variant.name == name)
            .map_or_else(|| name.to_string(), |variant| variant.label.to_lowercase())
    };
    match value {
        Value::Choice(name) => label_of(name),
        Value::Set(names) if names.is_empty() => "none".into(),
        Value::Set(names) => names
            .iter()
            .map(|name| label_of(name))
            .collect::<Vec<_>>()
            .join(", "),
        Value::List(names) if matches!(leaf.kind, Kind::Order(_)) => names
            .iter()
            .map(|name| label_of(name))
            .collect::<Vec<_>>()
            .join(" › "),
        other => other.to_string(),
    }
}

/// Return the mark that shows the source of a value.
#[must_use]
pub const fn source_mark(source: &Source) -> &'static str {
    match source {
        Source::Default => " ",
        Source::File {
            scope: Scope::Global,
            ..
        } => "G",
        Source::File {
            scope: Scope::Local,
            ..
        } => "L",
        Source::Live => "●",
    }
}

#[cfg(test)]
mod tests {
    use canopy::{
        derive_commands,
        input::{ModalToken, key::KeyCode},
        runtime::{PollLifetime, TurnInput},
        script::EvalRequest,
        testing::harness::Harness,
    };

    use super::*;
    use crate::{model::Schema, tests::Root};

    #[test]
    fn regression_a_choice_steps_by_any_delta() {
        let schema = Schema::of::<Root>();
        let order = schema.leaf("listing.order").expect("the root has an order");
        for (from, delta, to) in [
            ("natural", 1, "size"),
            ("natural", -1, "modified"),
            ("natural", 7, "size"),
            ("modified", i64::MAX, "natural"),
            ("modified", i64::MIN, "natural"),
        ] {
            assert_eq!(
                step_value(order, &Value::Choice(from.into()), delta),
                Some(Value::Choice(to.into())),
                "{from} by {delta}"
            );
        }
    }

    /// A modal pane that takes the focus.
    struct Pane;

    impl Widget for Pane {
        fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
            true
        }
    }

    /// An application that opens a modal of its own, as an inspector does,
    /// and counts the polls that the panel's close sends it.
    struct Opener {
        /// The store, to hear the panel close.
        store: Store<Root>,
        /// The modal pane.
        pane: Option<TypedId<Pane>>,
        /// The pane's open modal.
        other: Option<ModalToken>,
        /// How many times the opener polled.
        polls: usize,
    }

    #[derive_commands]
    impl Opener {
        /// Open the pane as a modal.
        #[command]
        pub fn open_other(&mut self, context: &mut dyn Context) -> Result<()> {
            let pane = self.pane.expect("the opener mounted");
            self.other =
                Some(context.open_modal(ModalOptions::new(context.node_id(), pane, pane))?);
            Ok(())
        }

        /// Close the pane's modal.
        #[command]
        pub fn close_other(&mut self, context: &mut dyn Context) -> Result<()> {
            context.close_modal(self.other.take().expect("the pane is open"))
        }

        /// Close the options panel, check that it reads closed, and fail, so
        /// that the dispatch discards the close.
        #[command]
        pub fn close_options_and_fail(&self, context: &mut dyn Context) -> Result<()> {
            let root = context.root_id();
            context.with_widget_mut(root, |options: &mut Options<Root>, context| {
                options.close(context)?;
                assert!(!options.is_open(context), "a closing panel reads closed");
                Ok(())
            })?;
            Err(Error::Invalid("the dispatch fails".into()))
        }
    }

    impl Widget for Opener {
        fn on_mount(&mut self, context: &mut dyn Context) -> Result<()> {
            self.pane = Some(context.add_modal(Pane)?);
            self.store
                .handle()
                .wake_on_close(context.wake_handle(PollLifetime::Node)?);
            Ok(())
        }

        fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
            true
        }

        fn poll(&mut self, _context: &mut dyn Context) -> Result<Option<Duration>> {
            self.polls += 1;
            Ok(None)
        }
    }

    impl Register for Opener {
        fn register(setup: &mut Setup) -> Result<()> {
            setup.add_commands::<Self>()
        }
    }

    /// Host an opener inside the options widget of `store`.
    fn harness(store: &Store<Root>) -> Harness {
        let opener = Opener {
            store: store.clone(),
            pane: None,
            other: None,
            polls: 0,
        };
        let mut harness = Harness::builder(Options::new(store, opener))
            .register::<Options<Root>>()
            .register::<Opener>()
            .size(80, 24)
            .build()
            .expect("the harness builds");
        harness.render().expect("the harness renders");
        harness
    }

    /// Run `source` in one turn of the app.
    fn turn_eval(harness: &mut Harness, source: &str) {
        harness
            .canopy
            .turn(TurnInput::StartEval(EvalRequest::new(source)))
            .expect("the turn runs");
    }

    /// Return the opener's poll count.
    fn polls(harness: &mut Harness) -> usize {
        harness
            .with_unique(|opener: &mut Opener, _| Ok(opener.polls))
            .expect("one opener")
    }

    /// Return whether the panel is open.
    fn panel_open(harness: &mut Harness) -> bool {
        harness
            .with_root_widget_context(|options: &mut Options<Root>, context| {
                Ok(options.is_open(context))
            })
            .expect("the root is the options widget")
    }

    #[test]
    fn regression_a_panel_over_another_modal_closes_with_it() {
        let store = Store::<Root>::default();
        let mut harness = harness(&store);
        harness.script("opener.open_other()").unwrap();
        harness.script("options.open()").unwrap();
        assert!(panel_open(&mut harness));
        let before = polls(&mut harness);
        turn_eval(&mut harness, "opener.close_other()");
        assert!(!panel_open(&mut harness));
        // The eval runs after the turn's polls, so the runtime polls the
        // widgets that its close woke in the next turn.
        harness.canopy.turn(TurnInput::Wake).unwrap();
        assert_eq!(store.backend().panel_closes(), 1);
        assert!(polls(&mut harness) > before, "the close polls the follower");
        // The panel opens again over the application.
        harness.script("options.open()").unwrap();
        assert!(panel_open(&mut harness));
        assert_eq!(store.backend().panel_closes(), 1);
    }

    #[test]
    fn the_panel_waits_for_the_close_of_the_modal_below_it() {
        let store = Store::<Root>::default();
        let mut harness = harness(&store);
        harness.script("opener.open_other()").unwrap();
        let other = harness
            .with_unique(|opener: &mut Opener, _| Ok(opener.other.expect("the pane is open")))
            .expect("one opener");
        let refused = harness.with_root_widget_context(|options: &mut Options<Root>, context| {
            context.close_modal(other)?;
            options.open(context, None, None)
        });
        assert!(matches!(refused, Err(Error::ModalClosing)), "{refused:?}");
        assert!(!panel_open(&mut harness));
        harness.script("opener.close_other()").unwrap();
        harness.script("options.open()").unwrap();
        assert!(panel_open(&mut harness));
        assert_eq!(
            store.backend().panel_closes(),
            0,
            "a refused open is no close"
        );
    }

    #[test]
    fn an_explicit_close_notes_the_close_once() {
        let store = Store::<Root>::default();
        let mut harness = harness(&store);
        harness.script("options.open()").unwrap();
        let before = polls(&mut harness);
        turn_eval(
            &mut harness,
            "options.close(); canopy.assert(not options.is_open()); options.close()",
        );
        assert!(!panel_open(&mut harness));
        harness.script("options.close()").unwrap();
        assert_eq!(store.backend().panel_closes(), 1);
        assert!(polls(&mut harness) > before);
    }

    #[test]
    fn esc_closes_the_panel_and_polls_the_follower_in_that_turn() {
        let store = Store::<Root>::default();
        let mut harness = harness(&store);
        harness.script("options.open()").unwrap();
        let before = polls(&mut harness);
        harness.key(KeyCode::Esc).unwrap();
        assert!(!panel_open(&mut harness));
        assert_eq!(store.backend().panel_closes(), 1);
        assert!(
            polls(&mut harness) > before,
            "the follower polled in the turn"
        );
    }

    #[test]
    fn a_discarded_close_reads_closed_then_open_and_notes_nothing() {
        let store = Store::<Root>::default();
        let mut harness = harness(&store);
        harness.script("options.open()").unwrap();
        assert!(harness.script("opener.close_options_and_fail()").is_err());
        assert!(panel_open(&mut harness));
        assert_eq!(store.backend().panel_closes(), 0);
    }

    #[test]
    fn a_file_that_fails_is_the_applications_failure() {
        let file = store_error(StoreError::File("options.toml: read-only".into()));
        assert!(matches!(file, Error::App(_)), "{file:?}");
        assert_eq!(file.to_string(), "options.toml: read-only");
        let refused = store_error(StoreError::NoFile(Scope::Local));
        assert!(matches!(refused, Error::Invalid(_)), "{refused:?}");
    }

    /// An application whose mount fails.
    struct Failing;

    impl Widget for Failing {
        fn on_mount(&mut self, _context: &mut dyn Context) -> Result<()> {
            Err(Error::Invalid("the application fails to mount".into()))
        }
    }

    #[test]
    fn a_failed_mount_leaves_the_widget_pending() {
        let store = Store::<Root>::default();
        let mut harness = Harness::new(Pane).expect("the harness builds");
        let result = harness.with_root_widget_context(|_: &mut Pane, context| {
            let options = context.create_detached(Options::new(&store, Failing))?;
            let root = context.root_id();
            let attached = context.attach(root, options);
            assert!(attached.is_err(), "the application's mount fails");
            context.update(options, |options: &mut Options<Root>| {
                assert!(!options.mount.is_mounted(), "the mount is pending");
                assert!(!options.told, "the store heard of no panel");
            })?;
            // The failed mount took the application, so the widget mounts
            // once only.
            let again = context.attach(root, options);
            let error = again.expect_err("a second mount fails").to_string();
            assert!(error.contains("mounted once already"), "{error}");
            Ok(())
        });
        result.expect("the detached widget stays");
    }
}
