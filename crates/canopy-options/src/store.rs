//! The layered store, its handles, and change notification.

use std::{
    any::Any,
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    error::Error,
    fmt, mem,
    ops::Deref,
    path::{Path, PathBuf},
    rc::Rc,
    result::Result as StdResult,
    sync::Arc,
};

use canopy::{
    Context,
    error::Result as CanopyResult,
    runtime::{NodeWakeHandle, NoticePost},
};

use crate::{
    file::{self, FileLayer, Scope, display_path},
    model::{Leaf, OptionGroup, Schema, SetError, Value, join_path},
    option_files::OptionFiles,
    widget::display_value,
};

/// The root value as the handles see it.
pub type AnyRoot = dyn Any + Send + Sync;

/// A projection from the root to a group.
type View<G> = Arc<dyn for<'a> Fn(&'a AnyRoot) -> &'a G + Send + Sync>;

/// A mutable projection from the root to a group.
type ViewMut<G> = Rc<dyn for<'a> Fn(&'a mut dyn Any) -> &'a mut G>;

/// A callback that a subscriber registers, which gets the root.
type RootCallback = Box<dyn FnMut(&mut dyn Context, &AnyRoot, &Changes) -> CanopyResult<()>>;

/// A write to the root.
type RootWrite = Box<dyn FnOnce(&mut dyn Any)>;

/// Gives the new value of a leaf from the value that it has.
pub type LeafStep = Box<dyn FnOnce(&Value) -> Value>;

/// The paths of the leaves that one change touched.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// The changed leaf paths.
    paths: Vec<String>,
}

impl Changes {
    /// Return whether no leaf changed.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// Return whether the leaf at `path` changed.
    #[must_use]
    pub fn contains(&self, path: &str) -> bool {
        self.paths.iter().any(|changed| changed == path)
    }

    /// Return whether a leaf at or below `prefix` changed. An empty prefix
    /// matches every change.
    #[must_use]
    pub fn touches(&self, prefix: &str) -> bool {
        self.paths.iter().any(|path| below(path, prefix))
    }

    /// Return the changed leaf paths.
    #[must_use]
    pub fn paths(&self) -> &[String] {
        &self.paths
    }
}

/// Return whether `path` is `prefix` or a path below it. An empty prefix
/// holds every path.
fn below(path: &str, prefix: &str) -> bool {
    prefix.is_empty()
        || path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('.'))
}

/// A store change that waits for a notification round to end. The changes
/// of a round run in call order after it.
enum Deferred {
    /// A write to the root.
    Write(RootWrite),
    /// A step of the leaf at a path.
    Step {
        /// The leaf path.
        path: String,
        /// The step.
        step: LeafStep,
    },
    /// A default for the leaf at a path.
    SetDefault {
        /// The leaf path.
        path: String,
        /// The default.
        value: Value,
    },
    /// The removal of the live values at or below a path, or of every live
    /// value.
    Revert(Option<String>),
    /// The removal of a leaf from the nearest file that sets it.
    Clear(String),
    /// A save of the live values to the file of a scope.
    Save(Scope),
}

/// Whether the store is notifying its subscribers.
enum Round {
    /// No notification runs, so a change runs at once.
    Idle,
    /// Subscribers are being notified. Changes queue until the round ends.
    Notifying {
        /// The changes that wait, in call order.
        queue: VecDeque<Deferred>,
    },
}

/// What a save did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Saved {
    /// The save wrote this file.
    Written(PathBuf),
    /// The file holds what the save would leave in it, so the save wrote
    /// nothing. So it is when no live value goes to the file, or when each
    /// equals the layers below it.
    Nothing,
    /// The save waits for a notification round, and posts its outcome as a
    /// notice when it runs.
    Deferred,
}

impl Saved {
    /// Return the notice of the save, or none for a save that waits, which
    /// posts its own.
    pub fn notice(&self) -> Option<String> {
        match self {
            Self::Written(file) => Some(format!("Saved to {}", display_path(file))),
            Self::Nothing => Some("Nothing to save".into()),
            Self::Deferred => None,
        }
    }
}

/// What a clear did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cleared {
    /// The clear removed the leaf from this file, or no file set it.
    Done(Option<PathBuf>),
    /// The clear waits for a notification round, and posts its outcome as a
    /// notice when it runs.
    Deferred,
}

impl Cleared {
    /// Return the outcome of a clear that ran: the file it changed, if any.
    /// A clear that waits has none.
    pub fn done(self) -> Option<Option<PathBuf>> {
        match self {
            Self::Done(file) => Some(file),
            Self::Deferred => None,
        }
    }
}

/// Return the notice of a live value that a command wrote to `leaf`.
pub fn value_notice(leaf: &Leaf, value: &Value) -> String {
    format!("{}: {}", leaf.label, display_value(leaf, value))
}

/// Return the notice of a clear of the leaf at `path`, which removed it from
/// `file`, or found no file that sets it.
pub fn cleared_notice(path: &str, file: Option<&Path>) -> String {
    match file {
        Some(file) => format!("Cleared {path} from {}", display_path(file)),
        None => format!("No option file sets {path}"),
    }
}

/// The layer that sets the effective value of a leaf.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// The declaration, or a default that a script set.
    Default,
    /// An option file.
    File {
        /// The file.
        path: PathBuf,
        /// The scope of the file.
        scope: Scope,
    },
    /// A live value of this run.
    Live,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Default => f.write_str("default"),
            Self::Live => f.write_str("live"),
            Self::File { path, .. } => write!(f, "{}", path.display()),
        }
    }
}

/// A store error that the options panel and scripts report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreError {
    /// A value cannot go into a path.
    Set {
        /// The path.
        path: String,
        /// The reason.
        error: SetError,
    },
    /// A save or a clear has no file to write.
    NoFile(Scope),
    /// A file cannot be read or written.
    File(String),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Set { path, error } => write!(f, "{path}: {error}"),
            Self::NoFile(Scope::Global) => f.write_str("no global options file"),
            Self::NoFile(Scope::Local) => f.write_str("no local directory"),
            Self::File(message) => f.write_str(message),
        }
    }
}

impl Error for StoreError {}

/// A subscriber: a path prefix, and its callback.
#[derive(Clone)]
struct Subscriber {
    /// The prefix of the paths the subscriber hears about.
    prefix: String,
    /// The callback.
    callback: Rc<RefCell<RootCallback>>,
    /// The wake of the widget that the subscriber serves, if any. The store
    /// forgets the subscriber once the wake expires.
    alive: Option<NodeWakeHandle>,
}

impl Subscriber {
    /// Return whether the widget that the subscriber serves is gone.
    fn is_expired(&self) -> bool {
        self.alive.as_ref().is_some_and(NodeWakeHandle::is_expired)
    }
}

/// The state of a store.
struct Inner<T> {
    /// The schema of the root.
    schema: Rc<Schema>,
    /// The defaults that scripts set.
    script_defaults: BTreeMap<String, Value>,
    /// The global file, which may not exist yet.
    global: Option<FileLayer>,
    /// The local files, from the outermost to the nearest.
    locals: Vec<FileLayer>,
    /// The file that a local save writes.
    local_target: Option<PathBuf>,
    /// The live values of this run.
    live: BTreeMap<String, Value>,
    /// The merged defaults and files.
    saved: Arc<T>,
    /// The saved value with the live values.
    current: Arc<T>,
    /// The subscribers. The store prunes the subscribers of widgets that
    /// are gone with the close wakes, and as a notification round opens.
    subscribers: Vec<Subscriber>,
    /// The widgets to poll as the options panel closes. The store prunes
    /// the wakes of widgets that are gone as it adds one and as the panel
    /// opens, so the list holds about one wake for each live follower.
    close_wakes: Vec<NodeWakeHandle>,
    /// The close wakes added while the panel is open, or none while it is
    /// closed. The panel's modal took the wakes as it opened, so the store
    /// wakes these itself as the panel closes.
    late_wakes: Option<Vec<NodeWakeHandle>>,
    /// How many times the panel closed.
    #[cfg(test)]
    panel_closes: usize,
    /// Whether subscribers are being notified, with the changes that wait.
    round: Round,
    /// Warnings that wait for a context to show them.
    warnings: Vec<String>,
}

impl<T> Inner<T> {
    /// Forget the wakes and the subscribers of widgets that are gone.
    fn prune(&mut self) {
        self.close_wakes.retain(|wake| !wake.is_expired());
        if let Some(late) = &mut self.late_wakes {
            late.retain(|wake| !wake.is_expired());
        }
        self.subscribers
            .retain(|subscriber| !subscriber.is_expired());
    }
}

impl<T: OptionGroup> Inner<T> {
    /// Return the file layers, from the lowest precedence to the highest.
    fn files(&self) -> impl Iterator<Item = &FileLayer> {
        self.global.iter().chain(self.locals.iter())
    }

    /// Merge the defaults and the files that precede the layer at `index` in
    /// [`Self::files`]. An index past the end merges every file.
    fn merged_below(&self, index: usize) -> T {
        let mut value = T::default();
        for (path, default) in &self.script_defaults {
            value.set(path, default).ok();
        }
        for layer in self.files().take(index) {
            for (path, file_value) in &layer.values {
                value.set(path, file_value).ok();
            }
        }
        value
    }

    /// Rebuild the saved and current values from the layers, and return the
    /// paths whose current value changed.
    fn rebuild(&mut self) -> Changes {
        let saved = self.merged_below(usize::MAX);
        let mut current = saved.clone();
        let live = mem::take(&mut self.live);
        for (path, value) in live {
            if current.set(&path, &value).is_ok() && saved.get(&path).as_ref() != Some(&value) {
                self.live.insert(path, value);
            }
        }
        let mut paths = Vec::new();
        self.current.changed(&current, "", &mut paths);
        self.saved = Arc::new(saved);
        self.current = Arc::new(current);
        Changes { paths }
    }

    /// Make `next` the current value, record its changed leaves as live
    /// values, and return them.
    ///
    /// Each changed leaf must pass the checks of its path, or nothing
    /// changes.
    fn commit(&mut self, next: T) -> StdResult<Changes, StoreError> {
        let mut paths = Vec::new();
        self.current.changed(&next, "", &mut paths);
        let mut probe = (*self.current).clone();
        for path in &paths {
            let value = next.get(path).unwrap_or(Value::Unset);
            probe.set(path, &value).map_err(|error| StoreError::Set {
                path: path.clone(),
                error,
            })?;
        }
        for path in &paths {
            let value = next.get(path).unwrap_or(Value::Unset);
            if self.saved.get(path).as_ref() == Some(&value) {
                self.live.remove(path);
            } else {
                self.live.insert(path.clone(), value);
            }
        }
        self.current = Arc::new(next);
        Ok(Changes { paths })
    }

    /// Return the index in [`Self::files`] of the file for `scope`, adding
    /// an empty layer when the file is not loaded yet.
    fn target_index(&mut self, scope: Scope) -> StdResult<usize, StoreError> {
        match scope {
            Scope::Global => {
                if self.global.is_none() {
                    return Err(StoreError::NoFile(Scope::Global));
                }
                Ok(0)
            }
            Scope::Local => {
                let target = self
                    .local_target
                    .clone()
                    .ok_or(StoreError::NoFile(Scope::Local))?;
                let offset = usize::from(self.global.is_some());
                if let Some(index) = self.locals.iter().position(|layer| layer.path == target) {
                    return Ok(offset + index);
                }
                self.locals.push(FileLayer::empty(target, Scope::Local));
                Ok(offset + self.locals.len() - 1)
            }
        }
    }

    /// Return the layer at `index` in [`Self::files`].
    fn layer_mut(&mut self, index: usize) -> &mut FileLayer {
        if let Some(global) = &mut self.global {
            if index == 0 {
                return global;
            }
            return &mut self.locals[index - 1];
        }
        &mut self.locals[index]
    }
}

/// Holds a notification round open, and closes it when dropped, so an
/// unwinding subscriber does not leave the store in a round.
struct RoundGuard<'a, T> {
    /// The store whose round is open.
    shared: &'a Shared<T>,
}

impl<'a, T> RoundGuard<'a, T> {
    /// Open a round on `shared`, and forget the subscribers of widgets that
    /// are gone.
    fn open(shared: &'a Shared<T>) -> Self {
        let mut inner = shared.inner.borrow_mut();
        inner.prune();
        inner.round = Round::Notifying {
            queue: VecDeque::new(),
        };
        drop(inner);
        Self { shared }
    }
}

impl<T> Drop for RoundGuard<'_, T> {
    fn drop(&mut self) {
        self.shared.inner.borrow_mut().round = Round::Idle;
    }
}

/// The shared state of a store, which the handles and the widget reach.
pub struct Shared<T> {
    /// The state.
    inner: RefCell<Inner<T>>,
}

/// A layered store of the options of type `T`.
///
/// The store merges the defaults, the global file, the local files, and the
/// live values of the run. Clones of a store share its state.
pub struct Store<T> {
    /// The shared state.
    shared: Rc<Shared<T>>,
}

impl<T> Clone for Store<T> {
    fn clone(&self) -> Self {
        Self {
            shared: Rc::clone(&self.shared),
        }
    }
}

impl<T: OptionGroup + Send + Sync> Default for Store<T> {
    fn default() -> Self {
        Self::load(&OptionFiles::default())
    }
}

impl<T: OptionGroup + Send + Sync> Store<T> {
    /// Load a store from `files`.
    ///
    /// Entries that do not load become warnings, which the options widget
    /// shows once it mounts.
    #[must_use]
    pub fn load(files: &OptionFiles) -> Self {
        let schema = Rc::new(Schema::of::<T>());
        let mut warnings: Vec<String> = schema
            .key_problems()
            .into_iter()
            .map(|problem| format!("options schema: {problem}"))
            .collect();
        let global = files.global.as_deref().map(|path| {
            let (layer, mut problems) = file::load_layer::<T>(&schema, path, Scope::Global);
            warnings.append(&mut problems);
            layer
        });
        let locals = files
            .locals
            .iter()
            .map(|path| {
                let (layer, mut problems) = file::load_layer::<T>(&schema, path, Scope::Local);
                warnings.append(&mut problems);
                layer
            })
            .collect();
        let mut inner = Inner {
            schema,
            script_defaults: BTreeMap::new(),
            global,
            locals,
            local_target: files.local_target.clone(),
            live: BTreeMap::new(),
            saved: Arc::new(T::default()),
            current: Arc::new(T::default()),
            subscribers: Vec::new(),
            close_wakes: Vec::new(),
            late_wakes: None,
            #[cfg(test)]
            panel_closes: 0,
            round: Round::Idle,
            warnings,
        };
        inner.rebuild();
        Self {
            shared: Rc::new(Shared {
                inner: RefCell::new(inner),
            }),
        }
    }

    /// Return a handle to the whole root.
    #[must_use]
    pub fn handle(&self) -> OptionsHandle<T> {
        OptionsHandle {
            backend: self.backend(),
            prefix: String::new(),
            view: Arc::new(root_view::<T>),
            view_mut: Rc::new(root_view_mut::<T>),
        }
    }

    /// Return the dynamic interface of the store, for the options widget.
    #[must_use]
    pub(crate) fn backend(&self) -> Rc<dyn Backend> {
        Rc::clone(&self.shared) as Rc<dyn Backend>
    }

    /// Return the current value.
    #[must_use]
    pub fn current(&self) -> Arc<T> {
        Arc::clone(&self.shared.inner.borrow().current)
    }
}

/// Project the root.
fn root_view<T: 'static>(root: &AnyRoot) -> &T {
    root.downcast_ref::<T>()
        .expect("an options handle projects its own root type")
}

/// Project the root for a write.
fn root_view_mut<T: 'static>(root: &mut dyn Any) -> &mut T {
    root.downcast_mut::<T>()
        .expect("an options handle projects its own root type")
}

/// The dynamic interface of a store, which hides its root type.
pub trait Backend {
    /// Return the schema of the root.
    fn schema(&self) -> Rc<Schema>;

    /// Return the current root.
    fn root(&self) -> Arc<AnyRoot>;

    /// Apply a typed write to the root, then notify the subscribers.
    fn update_root(&self, context: &mut dyn Context, write: RootWrite) -> CanopyResult<()>;

    /// Register a subscriber for the paths at or below `prefix`. A
    /// subscriber with `alive` lasts until that wake expires.
    fn subscribe_root(&self, prefix: String, alive: Option<NodeWakeHandle>, callback: RootCallback);

    /// Poll the widget of `wake` as the options panel closes.
    fn wake_on_close(&self, wake: NodeWakeHandle);

    /// Note that the panel opened, and return the wakes of the live widgets
    /// that asked to hear it close. The panel registers them with its modal,
    /// so the runtime polls them as the modal's end commits. A wake added
    /// while the panel is open waits for [`Self::panel_closed`].
    fn panel_opened(&self) -> Vec<NodeWakeHandle>;

    /// Return how many close wakes the store holds.
    #[cfg(test)]
    fn close_wake_count(&self) -> usize;

    /// Return how many subscribers the store holds.
    #[cfg(test)]
    fn subscriber_count(&self) -> usize;

    /// Note that the panel closed, and wake the widgets that asked to hear
    /// the close while it was open.
    fn panel_closed(&self) -> CanopyResult<()>;

    /// Return how many times the panel closed.
    #[cfg(test)]
    fn panel_closes(&self) -> usize;

    /// Return the current value of the leaf at `path`.
    fn get(&self, path: &str) -> Option<Value>;

    /// Return the saved value of the leaf at `path`.
    #[cfg(test)]
    fn saved(&self, path: &str) -> Option<Value>;

    /// Write a live value to the leaf at `path`, and return the value that the
    /// leaf then has. A write that waits for a notification round returns the
    /// value that it will write.
    fn set(
        &self,
        context: &mut dyn Context,
        path: &str,
        value: Value,
    ) -> CanopyResult<StdResult<Value, StoreError>>;

    /// Write the live value that `step` makes of the value of the leaf at
    /// `path`, and return the value that the leaf then has. A step that waits
    /// for a notification round takes the value that the leaf has as it runs.
    /// It returns none, and posts its outcome as a notice.
    fn step(
        &self,
        context: &mut dyn Context,
        path: &str,
        step: LeafStep,
    ) -> CanopyResult<StdResult<Option<Value>, StoreError>>;

    /// Write a default to the leaf at `path`.
    fn set_default(
        &self,
        context: &mut dyn Context,
        path: &str,
        value: Value,
    ) -> CanopyResult<StdResult<(), StoreError>>;

    /// Remove the live value of the leaf at `path`, or every live value.
    fn revert(&self, context: &mut dyn Context, path: Option<&str>) -> CanopyResult<()>;

    /// Remove the leaf at `path` from the nearest file that sets it, and
    /// return what the clear did.
    fn clear(
        &self,
        context: &mut dyn Context,
        path: &str,
    ) -> CanopyResult<StdResult<Cleared, StoreError>>;

    /// Save the live values to the file for `scope`, and return what the
    /// save did.
    fn save(
        &self,
        context: &mut dyn Context,
        scope: Scope,
    ) -> CanopyResult<StdResult<Saved, StoreError>>;

    /// Return the file that a save for `scope` writes.
    fn save_target(&self, scope: Scope) -> Option<PathBuf>;

    /// Return the layer that sets the effective value of the leaf at `path`.
    fn source(&self, path: &str) -> Source;

    /// Return whether a leaf at or below `prefix` has a live value.
    fn has_live_at(&self, prefix: &str) -> bool;

    /// Return the warnings that wait to show, and clear them.
    fn take_warnings(&self) -> Vec<String>;
}

impl<T: OptionGroup + Send + Sync> Shared<T> {
    /// Queue the change that `change` makes of `value` until the open
    /// notification round ends. With no round open, return `value`, so the
    /// caller makes the change now.
    fn defer<V>(&self, value: V, change: impl FnOnce(V) -> Deferred) -> Option<V> {
        match &mut self.inner.borrow_mut().round {
            Round::Notifying { queue } => {
                queue.push_back(change(value));
                None
            }
            Round::Idle => Some(value),
        }
    }

    /// Notify the subscribers of `changes` in a round, then run the changes
    /// that arrived during it, in call order, and notify theirs.
    ///
    /// Every subscriber runs, also after a failure. The failures become one
    /// error notice, after the notices of the deferred changes.
    fn notify(&self, context: &mut dyn Context, changes: &Changes) -> CanopyResult<()> {
        let mut failures = Vec::new();
        let mut notices = Vec::new();
        {
            let _round = RoundGuard::open(self);
            self.call_subscribers(context, changes, &mut failures);
            loop {
                let next = match &mut self.inner.borrow_mut().round {
                    Round::Notifying { queue } => queue.pop_front(),
                    Round::Idle => None,
                };
                let Some(change) = next else {
                    break;
                };
                match self.apply(change) {
                    Ok((changes, notice)) => {
                        notices.extend(notice);
                        self.call_subscribers(context, &changes, &mut failures);
                    }
                    Err(error) => failures.push(error.to_string()),
                }
            }
        }
        for notice in notices {
            context.notify(NoticePost::info(notice))?;
        }
        if !failures.is_empty() {
            context.notify(NoticePost::error(format!(
                "options: {}",
                failures.join("; ")
            )))?;
        }
        Ok(())
    }

    /// Call the subscribers that `changes` touch, with the current root, and
    /// collect their failures.
    fn call_subscribers(
        &self,
        context: &mut dyn Context,
        changes: &Changes,
        failures: &mut Vec<String>,
    ) {
        if changes.is_empty() {
            return;
        }
        let (subscribers, current) = {
            let inner = self.inner.borrow();
            (inner.subscribers.clone(), Arc::clone(&inner.current))
        };
        for subscriber in subscribers {
            if !changes.touches(&subscriber.prefix) {
                continue;
            }
            let Ok(mut callback) = subscriber.callback.try_borrow_mut() else {
                continue;
            };
            let root: &AnyRoot = &*current;
            if let Err(error) = callback(context, root, changes) {
                failures.push(error.message());
            }
        }
    }

    /// Run a deferred change, and return its changed paths and the notice
    /// that reports it.
    fn apply(&self, change: Deferred) -> StdResult<(Changes, Option<String>), StoreError> {
        match change {
            Deferred::Write(write) => self.write_now(write).map(|changes| (changes, None)),
            Deferred::Step { path, step } => {
                let (value, changes) = self.step_now(&path, step)?;
                let inner = self.inner.borrow();
                let notice = inner
                    .schema
                    .leaf(&path)
                    .map(|leaf| value_notice(leaf, &value));
                Ok((changes, notice))
            }
            Deferred::SetDefault { path, value } => Ok((self.set_default_now(path, value), None)),
            Deferred::Revert(path) => Ok((self.revert_now(path.as_deref()), None)),
            Deferred::Clear(path) => self
                .clear_now(&path)
                .map(|(file, changes)| (changes, Some(cleared_notice(&path, file.as_deref())))),
            Deferred::Save(scope) => self
                .save_now(scope)
                .map(|(saved, changes)| (changes, saved.notice())),
        }
    }

    /// Run `write` on a copy of the current value, then commit it.
    ///
    /// The store is not borrowed while `write` runs, so the write can read
    /// the store.
    fn write_now(&self, write: RootWrite) -> StdResult<Changes, StoreError> {
        let mut next = (*self.inner.borrow().current).clone();
        write(&mut next);
        self.inner.borrow_mut().commit(next)
    }

    /// Write the live value that `step` makes of the value of the leaf at
    /// `path`, and return the new value and the changes.
    fn step_now(&self, path: &str, step: LeafStep) -> StdResult<(Value, Changes), StoreError> {
        let mut next = (*self.inner.borrow().current).clone();
        let value = step(&next.get(path).unwrap_or(Value::Unset));
        next.set(path, &value).map_err(|error| StoreError::Set {
            path: path.to_string(),
            error,
        })?;
        let changes = self.inner.borrow_mut().commit(next)?;
        Ok((value, changes))
    }

    /// Set the default of the leaf at `path`, and return the changes.
    fn set_default_now(&self, path: String, value: Value) -> Changes {
        let mut inner = self.inner.borrow_mut();
        inner.script_defaults.insert(path, value);
        inner.rebuild()
    }

    /// Remove the live values at or below `path`, or every live value, and
    /// return the changes.
    fn revert_now(&self, path: Option<&str>) -> Changes {
        let mut inner = self.inner.borrow_mut();
        match path {
            Some(path) => {
                if inner.schema.leaf(path).is_some() {
                    inner.live.remove(path);
                } else {
                    inner.live.retain(|live, _| !below(live, path));
                }
            }
            None => inner.live.clear(),
        }
        inner.rebuild()
    }

    /// Remove the leaf at `path` from the nearest file that sets it, and
    /// return that file, if any, and the changes.
    fn clear_now(&self, path: &str) -> StdResult<(Option<PathBuf>, Changes), StoreError> {
        let found = {
            let inner = self.inner.borrow();
            inner
                .files()
                .enumerate()
                .filter(|(_, layer)| layer.values.contains_key(path))
                .map(|(index, layer)| (index, layer.path.clone()))
                .last()
        };
        let Some((index, file)) = found else {
            return Ok((None, Changes::default()));
        };
        Self::edit_file(&file, &[(path.to_string(), None)])?;
        let mut inner = self.inner.borrow_mut();
        inner.layer_mut(index).values.remove(path);
        Ok((Some(file), inner.rebuild()))
    }

    /// Save the live values to the file for `scope`, and return what the
    /// save did and the changes.
    fn save_now(&self, scope: Scope) -> StdResult<(Saved, Changes), StoreError> {
        let (file, edits, index) = {
            let mut inner = self.inner.borrow_mut();
            let index = inner.target_index(scope)?;
            let below = inner.merged_below(index);
            let file = inner.layer_mut(index).path.clone();
            let mut edits = Vec::new();
            for (path, value) in &inner.live {
                let global_only = inner.schema.leaf(path).is_some_and(|leaf| leaf.global);
                if scope == Scope::Local && global_only {
                    continue;
                }
                let lower = below.get(path);
                // A file cannot unset a value that a layer below sets, so
                // such a value stays live.
                if *value == Value::Unset && lower.as_ref() != Some(&Value::Unset) {
                    continue;
                }
                let entry = (lower.as_ref() != Some(value)).then(|| value.clone());
                edits.push((path.clone(), entry));
            }
            (file, edits, index)
        };
        if edits.is_empty() {
            return Ok((Saved::Nothing, Changes::default()));
        }
        let wrote = Self::edit_file(&file, &edits)?;
        let mut inner = self.inner.borrow_mut();
        let layer = inner.layer_mut(index);
        for (path, value) in edits {
            match value {
                Some(value) => {
                    layer.values.insert(path, value);
                }
                None => {
                    layer.values.remove(&path);
                }
            }
        }
        let saved = if wrote {
            Saved::Written(file)
        } else {
            Saved::Nothing
        };
        Ok((saved, inner.rebuild()))
    }

    /// Return `path` if it names a leaf, or an error.
    fn leaf_path(&self, path: &str) -> StdResult<String, StoreError> {
        if self.inner.borrow().schema.leaf(path).is_some() {
            Ok(path.to_string())
        } else {
            Err(StoreError::Set {
                path: path.to_string(),
                error: SetError::UnknownPath,
            })
        }
    }

    /// Write `edits` to the file at `path`, reading it first so that the
    /// rest of the file stays. Edits that change nothing in it write nothing.
    /// Return whether they wrote the file.
    fn edit_file(path: &Path, edits: &[(String, Option<Value>)]) -> StdResult<bool, StoreError> {
        let mut document = file::read_document(path)
            .map_err(StoreError::File)?
            .unwrap_or_default();
        if !file::apply_edits(&mut document, edits) {
            return Ok(false);
        }
        file::write_atomic(path, &document.to_string())
            .map_err(|error| StoreError::File(format!("{}: {error}", path.display())))?;
        Ok(true)
    }
}

impl<T: OptionGroup + Send + Sync> Backend for Shared<T> {
    fn schema(&self) -> Rc<Schema> {
        Rc::clone(&self.inner.borrow().schema)
    }

    fn root(&self) -> Arc<AnyRoot> {
        Arc::clone(&self.inner.borrow().current) as Arc<AnyRoot>
    }

    fn update_root(&self, context: &mut dyn Context, write: RootWrite) -> CanopyResult<()> {
        let Some(write) = self.defer(write, Deferred::Write) else {
            return Ok(());
        };
        match self.write_now(write) {
            Ok(changes) => self.notify(context, &changes),
            Err(error) => context.notify(NoticePost::error(format!("options: {error}"))),
        }
    }

    fn subscribe_root(
        &self,
        prefix: String,
        alive: Option<NodeWakeHandle>,
        callback: RootCallback,
    ) {
        self.inner.borrow_mut().subscribers.push(Subscriber {
            prefix,
            callback: Rc::new(RefCell::new(callback)),
            alive,
        });
    }

    fn wake_on_close(&self, wake: NodeWakeHandle) {
        let mut inner = self.inner.borrow_mut();
        inner.prune();
        if let Some(late) = &mut inner.late_wakes {
            late.push(wake.clone());
        }
        inner.close_wakes.push(wake);
    }

    fn panel_opened(&self) -> Vec<NodeWakeHandle> {
        let mut inner = self.inner.borrow_mut();
        inner.prune();
        inner.late_wakes = Some(Vec::new());
        inner.close_wakes.clone()
    }

    #[cfg(test)]
    fn close_wake_count(&self) -> usize {
        self.inner.borrow().close_wakes.len()
    }

    #[cfg(test)]
    fn subscriber_count(&self) -> usize {
        self.inner.borrow().subscribers.len()
    }

    fn panel_closed(&self) -> CanopyResult<()> {
        let late = {
            let mut inner = self.inner.borrow_mut();
            #[cfg(test)]
            {
                inner.panel_closes += 1;
            }
            inner.late_wakes.take().unwrap_or_default()
        };
        for wake in late {
            wake.wake()?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn panel_closes(&self) -> usize {
        self.inner.borrow().panel_closes
    }

    fn get(&self, path: &str) -> Option<Value> {
        let inner = self.inner.borrow();
        inner.schema.leaf(path)?;
        inner.current.get(path)
    }

    #[cfg(test)]
    fn saved(&self, path: &str) -> Option<Value> {
        let inner = self.inner.borrow();
        inner.schema.leaf(path)?;
        inner.saved.get(path)
    }

    fn set(
        &self,
        context: &mut dyn Context,
        path: &str,
        value: Value,
    ) -> CanopyResult<StdResult<Value, StoreError>> {
        let path = match self.leaf_path(path) {
            Ok(path) => path,
            Err(error) => return Ok(Err(error)),
        };
        let mut probe = (*self.inner.borrow().current).clone();
        if let Err(error) = probe.set(&path, &value) {
            return Ok(Err(StoreError::Set { path, error }));
        }
        let waits = matches!(self.inner.borrow().round, Round::Notifying { .. });
        let write: RootWrite = Box::new({
            let path = path.clone();
            move |root| {
                root_view_mut::<T>(root).set(&path, &value).ok();
            }
        });
        self.update_root(context, write)?;
        // A subscriber of the write can change the leaf again.
        let written = if waits {
            probe.get(&path)
        } else {
            self.get(&path)
        };
        Ok(Ok(written.unwrap_or(Value::Unset)))
    }

    fn step(
        &self,
        context: &mut dyn Context,
        path: &str,
        step: LeafStep,
    ) -> CanopyResult<StdResult<Option<Value>, StoreError>> {
        let path = match self.leaf_path(path) {
            Ok(path) => path,
            Err(error) => return Ok(Err(error)),
        };
        let Some((path, step)) =
            self.defer((path, step), |(path, step)| Deferred::Step { path, step })
        else {
            return Ok(Ok(None));
        };
        match self.step_now(&path, step) {
            Ok((value, changes)) => {
                self.notify(context, &changes)?;
                // A subscriber of the write can change the leaf again.
                Ok(Ok(Some(self.get(&path).unwrap_or(value))))
            }
            Err(error) => Ok(Err(error)),
        }
    }

    fn set_default(
        &self,
        context: &mut dyn Context,
        path: &str,
        value: Value,
    ) -> CanopyResult<StdResult<(), StoreError>> {
        let path = match self.leaf_path(path) {
            Ok(path) => path,
            Err(error) => return Ok(Err(error)),
        };
        let mut probe = T::default();
        if let Err(error) = probe.set(&path, &value) {
            return Ok(Err(StoreError::Set { path, error }));
        }
        let Some((path, value)) = self.defer((path, value), |(path, value)| Deferred::SetDefault {
            path,
            value,
        }) else {
            return Ok(Ok(()));
        };
        let changes = self.set_default_now(path, value);
        self.notify(context, &changes).map(Ok)
    }

    fn revert(&self, context: &mut dyn Context, path: Option<&str>) -> CanopyResult<()> {
        let Some(path) = self.defer(path, |path| Deferred::Revert(path.map(str::to_string))) else {
            return Ok(());
        };
        let changes = self.revert_now(path);
        self.notify(context, &changes)
    }

    fn clear(
        &self,
        context: &mut dyn Context,
        path: &str,
    ) -> CanopyResult<StdResult<Cleared, StoreError>> {
        let path = match self.leaf_path(path) {
            Ok(path) => path,
            Err(error) => return Ok(Err(error)),
        };
        let Some(path) = self.defer(path, Deferred::Clear) else {
            return Ok(Ok(Cleared::Deferred));
        };
        match self.clear_now(&path) {
            Ok((file, changes)) => {
                self.notify(context, &changes)?;
                Ok(Ok(Cleared::Done(file)))
            }
            Err(error) => Ok(Err(error)),
        }
    }

    fn save(
        &self,
        context: &mut dyn Context,
        scope: Scope,
    ) -> CanopyResult<StdResult<Saved, StoreError>> {
        let Some(scope) = self.defer(scope, Deferred::Save) else {
            return Ok(Ok(Saved::Deferred));
        };
        match self.save_now(scope) {
            Ok((saved, changes)) => {
                self.notify(context, &changes)?;
                Ok(Ok(saved))
            }
            Err(error) => Ok(Err(error)),
        }
    }

    fn save_target(&self, scope: Scope) -> Option<PathBuf> {
        let inner = self.inner.borrow();
        match scope {
            Scope::Global => inner.global.as_ref().map(|layer| layer.path.clone()),
            Scope::Local => inner.local_target.clone(),
        }
    }

    fn source(&self, path: &str) -> Source {
        let inner = self.inner.borrow();
        if inner.schema.leaf(path).is_none() {
            return Source::Default;
        }
        if inner.live.contains_key(path) {
            return Source::Live;
        }
        inner
            .files()
            .filter(|layer| layer.values.contains_key(path))
            .last()
            .map_or(Source::Default, |layer| Source::File {
                path: layer.path.clone(),
                scope: layer.scope,
            })
    }

    fn has_live_at(&self, prefix: &str) -> bool {
        self.inner
            .borrow()
            .live
            .keys()
            .any(|path| below(path, prefix))
    }

    fn take_warnings(&self) -> Vec<String> {
        mem::take(&mut self.inner.borrow_mut().warnings)
    }
}

/// A snapshot of one group of the options, which keeps the root alive.
///
/// A snapshot is `Send`, so a worker thread can keep it.
pub struct Snapshot<G> {
    /// The root.
    root: Arc<AnyRoot>,
    /// The projection to the group.
    view: View<G>,
}

impl<G> Clone for Snapshot<G> {
    fn clone(&self) -> Self {
        Self {
            root: Arc::clone(&self.root),
            view: Arc::clone(&self.view),
        }
    }
}

impl<G> Deref for Snapshot<G> {
    type Target = G;

    fn deref(&self) -> &G {
        (self.view)(&*self.root)
    }
}

impl<G: fmt::Debug> fmt::Debug for Snapshot<G> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&**self, f)
    }
}

/// A handle to one group of a store.
///
/// The handle hides the root type of the store, so a reusable widget can
/// take a handle to its own group. Clones share the store.
pub struct OptionsHandle<G> {
    /// The store.
    backend: Rc<dyn Backend>,
    /// The path of the group.
    prefix: String,
    /// The projection to the group.
    view: View<G>,
    /// The projection to the group, for writes.
    view_mut: ViewMut<G>,
}

impl<G> Clone for OptionsHandle<G> {
    fn clone(&self) -> Self {
        Self {
            backend: Rc::clone(&self.backend),
            prefix: self.prefix.clone(),
            view: Arc::clone(&self.view),
            view_mut: Rc::clone(&self.view_mut),
        }
    }
}

impl<G: 'static> OptionsHandle<G> {
    /// Return a snapshot of the current value of the group.
    #[must_use]
    pub fn get(&self) -> Snapshot<G> {
        Snapshot {
            root: self.backend.root(),
            view: Arc::clone(&self.view),
        }
    }

    /// Return the path of the group, which is empty for the root.
    #[must_use]
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// Change the group with `write`, then notify the subscribers.
    ///
    /// A write during a notification waits until the notification ends.
    pub fn update(
        &self,
        context: &mut dyn Context,
        write: impl FnOnce(&mut G) + 'static,
    ) -> CanopyResult<()> {
        let view_mut = Rc::clone(&self.view_mut);
        self.backend
            .update_root(context, Box::new(move |root| write(view_mut(root))))
    }

    /// Call `callback` after each change at or below `path`, relative to the
    /// group. An empty path hears every change of the group.
    pub fn subscribe(
        &self,
        path: &str,
        callback: impl FnMut(&mut dyn Context, &G, &Changes) -> CanopyResult<()> + 'static,
    ) {
        self.subscribe_while(path, None, callback);
    }

    /// Subscribe as [`Self::subscribe`] does, until the wake `alive`
    /// expires, if given.
    pub(crate) fn subscribe_while(
        &self,
        path: &str,
        alive: Option<NodeWakeHandle>,
        mut callback: impl FnMut(&mut dyn Context, &G, &Changes) -> CanopyResult<()> + 'static,
    ) {
        let view = Arc::clone(&self.view);
        self.backend.subscribe_root(
            join_path(&self.prefix, path),
            alive,
            Box::new(move |context, root, changes| callback(context, view(root), changes)),
        );
    }

    /// Poll the widget of `wake` as the options panel closes.
    ///
    /// The panel holds the focus while it is open and gives it back as it
    /// closes, so a widget that moves the focus after a change does so at
    /// this poll.
    pub fn wake_on_close(&self, wake: NodeWakeHandle) {
        self.backend.wake_on_close(wake);
    }

    /// Return the full path of a leaf below the group.
    #[must_use]
    pub fn path(&self, path: &str) -> String {
        join_path(&self.prefix, path)
    }

    /// Return a handle to a group below this one.
    ///
    /// `name` is the field name of the group, or an empty name for a
    /// flattened group. `view` and `view_mut` project this group to it.
    #[must_use]
    pub fn narrow<H: 'static>(
        &self,
        name: &str,
        view: fn(&G) -> &H,
        view_mut: fn(&mut G) -> &mut H,
    ) -> OptionsHandle<H> {
        let outer = Arc::clone(&self.view);
        let outer_mut = Rc::clone(&self.view_mut);
        OptionsHandle {
            backend: Rc::clone(&self.backend),
            prefix: join_path(&self.prefix, name),
            view: compose_view(outer, view),
            view_mut: compose_view_mut(outer_mut, view_mut),
        }
    }

    /// Return the dynamic interface of the store.
    #[must_use]
    pub(crate) fn backend(&self) -> Rc<dyn Backend> {
        Rc::clone(&self.backend)
    }
}

/// Compose a projection with a field projection.
fn compose_view<G: 'static, H: 'static>(outer: View<G>, view: fn(&G) -> &H) -> View<H> {
    Arc::new(move |root: &AnyRoot| view(outer(root)))
}

/// Compose a write projection with a field projection.
fn compose_view_mut<G: 'static, H: 'static>(
    outer: ViewMut<G>,
    view_mut: fn(&mut G) -> &mut H,
) -> ViewMut<H> {
    Rc::new(move |root: &mut dyn Any| view_mut(outer(root)))
}
