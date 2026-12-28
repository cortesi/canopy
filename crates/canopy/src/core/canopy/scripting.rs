//! Script lifecycle: API finalization, startup and config scripts, default
//! bindings, fixtures, and the script journal.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt, fs,
    path::{Path as FsPath, PathBuf},
    sync::Arc,
    time::Instant,
};

use ruau::{filesystem::DirectoryMountsError, source::SourceProvider, vm::Scope};

use super::Canopy;
#[cfg(any(test, feature = "testing"))]
use super::EvalRequest;
#[cfg(any(test, feature = "testing"))]
use crate::commands::ArgValue;
use crate::{
    NodeId,
    core::{
        fixture::{Fixture, FixtureInfo},
        inputmap,
    },
    error,
    error::Result,
    script,
};

/// Script that the application registered for other scripts to run.
struct RegisteredScript {
    /// Source text of the script.
    source: String,
    /// The compiled script, once `finalize_api()` has run.
    compiled: Option<script::ScriptId>,
}

impl RegisteredScript {
    /// Hold `source` until `finalize_api()` compiles it.
    fn new(source: &str) -> Self {
        Self {
            source: source.to_owned(),
            compiled: None,
        }
    }
}

/// Owner name of the shared navigation keys, which every application offers as
/// `nav.default_bindings()`.
const NAV_OWNER: &str = "nav";

/// Default bindings of the navigation intents, one set for every widget that
/// moves.
///
/// The bindings have no path, so a binding with a path outranks them at the
/// same node. A text field keeps its own keys, because the runtime scrolls for
/// a navigation intent only where the widget would leave the key.
const NAV_BINDINGS: &str = r#"
canopy.keymap({
    { key = { "Up", "k" }, description = "Up", action = "canopy.nav.up" },
    { key = { "Down", "j" }, description = "Down", action = "canopy.nav.down" },
    { key = { "Left", "h" }, description = "Left", action = "canopy.nav.left" },
    { key = { "Right", "l" }, description = "Right", action = "canopy.nav.right" },
    { key = "PageUp", description = "Page up", action = "canopy.nav.page_up" },
    { key = { "PageDown", "Space" }, description = "Page down", action = "canopy.nav.page_down" },
    { key = { "Home", "g" }, description = "First", action = "canopy.nav.first" },
    { key = { "End", "G" }, description = "Last", action = "canopy.nav.last" },
})
"#;

/// Name of the default configuration as a startup source.
const DEFAULT_CONFIG_NAME: &str = "default_config";

/// Registered app startup script metadata.
pub(super) struct StartupScript {
    /// Human-readable startup script name.
    name: String,
    /// Source text evaluated during startup.
    source: String,
    /// The compiled script, once `finalize_api()` has run.
    compiled: Option<script::ScriptId>,
}

/// What `finalize_api()` produced.
struct Finalized {
    /// Luau API definition text.
    api_text: String,
    /// Persistent Luau module source, if roots are configured.
    module_source: Option<Arc<script::ScriptModuleSource>>,
}

/// Whether automatic startup has run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Startup {
    /// Startup runs at the first frame preparation.
    #[default]
    Pending,
    /// Startup ran, or was attempted and failed; it does not run again.
    Ran,
}

/// Reversible callback and binding state for one startup script attempt.
struct StartupAttempt {
    /// Bindings and modes before the script ran.
    bindings: inputmap::BindingsSnapshot,
    /// Deferred hook queue before the script ran.
    hooks: Vec<script::LuauFunctionId>,
}

/// Paired implementation and declaration module found under a script root.
struct ScriptDeclarationPair {
    /// Implementation source path.
    implementation_path: PathBuf,
    /// Declaration source path.
    declaration_path: PathBuf,
}

/// Default maximum number of retained script journal entries.
const DEFAULT_SCRIPT_JOURNAL_LIMIT: usize = 1024;

/// The script host and the sources, callbacks, and registrations it runs.
pub struct ScriptState {
    /// Script execution host.
    pub(crate) host: script::LuauHost,
    /// Stack of active script dispatch origins for the current VM invocation.
    pub(crate) context_stack: Vec<NodeId>,
    /// What `finalize_api()` produced, once it has run.
    finalized: Option<Finalized>,
    /// Configured persistent Luau module roots.
    pub(super) module_roots: script::ScriptModuleRoots,
    /// App-level startup scripts run before user and project init files.
    pub(super) startup_scripts: Vec<StartupScript>,
    /// Binding targets whose release is deferred until a startup attempt
    /// commits.
    pub(super) deferred_binding_releases: Option<Vec<script::LuauFunctionId>>,
    /// Registered default binding scripts keyed by owner name, the shared
    /// navigation keys among them.
    default_bindings: HashMap<String, RegisteredScript>,
    /// Registered default configuration, which scripts run with
    /// `canopy.default_config()`.
    default_config: Option<RegisteredScript>,
    /// Whether the default configuration is running, so that it cannot run
    /// itself.
    default_config_running: bool,
    /// Registered named fixtures keyed by fixture name.
    fixtures: HashMap<String, Fixture>,
    /// Name of the fixture that was applied last, if any.
    applied_fixture: Option<String>,
    /// Calls of `canopy.wait_for` that the running evaluation is in, oldest
    /// first. An evaluation that ends in one leaves it here for its error.
    waits: Vec<Arc<script::Wait>>,
}

impl Default for ScriptState {
    fn default() -> Self {
        Self {
            host: script::LuauHost::new(),
            context_stack: Vec::new(),
            finalized: None,
            module_roots: script::ScriptModuleRoots::default(),
            startup_scripts: Vec::new(),
            deferred_binding_releases: None,
            default_bindings: HashMap::from([(
                NAV_OWNER.to_string(),
                RegisteredScript::new(NAV_BINDINGS),
            )]),
            default_config: None,
            default_config_running: false,
            fixtures: HashMap::new(),
            applied_fixture: None,
            waits: Vec::new(),
        }
    }
}

impl ScriptState {
    /// Forget the waits of the last evaluation, before another starts.
    pub(super) fn clear_waits(&mut self) {
        self.waits.clear();
    }

    /// Note that the running evaluation waits in `wait`.
    pub(crate) fn begin_wait(&mut self, wait: Arc<script::Wait>) {
        self.waits.retain(|wait| !wait.is_over());
        self.waits.push(wait);
    }

    /// Name the place of the wait that an evaluation was in when its time ran
    /// out. Another error returns as it is.
    pub(super) fn name_wait(&self, error: error::Error) -> error::Error {
        let error::Error::ScriptTimeout {
            timeout_ms,
            waited_at: None,
        } = error
        else {
            return error;
        };
        let wait = self.waits.iter().rev().find(|wait| !wait.is_over());
        error::Error::ScriptTimeout {
            timeout_ms,
            waited_at: wait.and_then(|wait| wait.place.clone()),
        }
    }

    /// Return the finalized persistent Luau module source, if any.
    pub(super) fn module_source(&self) -> Option<&Arc<script::ScriptModuleSource>> {
        self.finalized.as_ref()?.module_source.as_ref()
    }

    /// Register a Luau script as the default bindings for a command owner.
    pub(super) fn register_default_bindings(&mut self, owner: &str, script: &str) -> Result<()> {
        if owner.trim().is_empty() {
            return Err(error::Error::Invalid(
                "default binding owner name cannot be empty".into(),
            ));
        }
        if let Some(existing) = self.default_bindings.get(owner) {
            if existing.source == script {
                return Ok(());
            }
            return Err(error::Error::Invalid(format!(
                "conflicting default bindings already registered for owner {owner}"
            )));
        }
        self.default_bindings
            .insert(owner.to_string(), RegisteredScript::new(script));
        Ok(())
    }

    /// Register the default configuration of the application.
    pub(super) fn register_default_config(&mut self, source: &str) -> Result<()> {
        match &self.default_config {
            Some(existing) if existing.source == source => Ok(()),
            Some(_) => Err(error::Error::Invalid(
                "another default configuration is already registered".into(),
            )),
            None => {
                self.default_config = Some(RegisteredScript::new(source));
                Ok(())
            }
        }
    }

    /// Register an application startup script.
    pub(super) fn register_startup_script(&mut self, name: &str, source: &str) -> Result<()> {
        if name.trim().is_empty() {
            return Err(error::Error::Invalid(
                "startup script name cannot be empty".into(),
            ));
        }
        if let Some(existing) = self
            .startup_scripts
            .iter()
            .find(|script| script.name == name)
        {
            if existing.source == source {
                return Ok(());
            }
            return Err(error::Error::Invalid(format!(
                "conflicting startup script already registered for {name}"
            )));
        }
        self.startup_scripts.push(StartupScript {
            name: name.to_string(),
            source: source.to_string(),
            compiled: None,
        });
        Ok(())
    }

    /// Register a named fixture available to headless and live automation.
    pub(super) fn register_fixture(&mut self, fixture: Fixture) -> Result<()> {
        if fixture.name.trim().is_empty() {
            return Err(error::Error::Invalid("fixture name cannot be empty".into()));
        }
        if let Some(existing) = self.fixtures.get(&fixture.name) {
            if Arc::ptr_eq(&existing.setup, &fixture.setup) {
                return Ok(());
            }
            return Err(error::Error::Invalid(format!(
                "conflicting fixture already registered for {}",
                fixture.name
            )));
        }
        self.fixtures.insert(fixture.name.clone(), fixture);
        Ok(())
    }
}

/// Bounded in-memory history of script evaluations.
pub struct ScriptJournal {
    /// Retained entries, oldest first.
    entries: Vec<ScriptJournalEntry>,
    /// Next entry id; never reused, even after entries are evicted.
    next_id: u64,
    /// Maximum number of retained entries; the oldest are evicted first.
    limit: usize,
}

impl Default for ScriptJournal {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            next_id: 1,
            limit: DEFAULT_SCRIPT_JOURNAL_LIMIT,
        }
    }
}

impl ScriptJournal {
    /// Allocate the id of the next entry.
    fn allocate_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Append an entry and evict the oldest entries beyond the limit.
    fn push(&mut self, entry: ScriptJournalEntry) {
        self.entries.push(entry);
        self.enforce_limit();
    }

    /// Replace the retention limit and evict the oldest entries beyond it.
    #[cfg(any(test, feature = "testing"))]
    pub(super) fn set_limit(&mut self, limit: usize) {
        self.limit = limit;
        self.enforce_limit();
    }

    /// Evict the oldest entries beyond the retention limit.
    fn enforce_limit(&mut self) {
        if self.entries.len() > self.limit {
            let excess = self.entries.len() - self.limit;
            self.entries.drain(..excess);
        }
    }
}

/// Baseline captured when a journaled script evaluation begins.
///
/// Nested evaluations record only the logs and assertions they add on top of
/// the enclosing evaluation's state.
#[derive(Clone, Copy)]
pub struct ScriptJournalBaseline {
    /// Evaluation start time.
    started: Instant,
    /// Log count at evaluation start.
    logs: usize,
    /// Assertion count at evaluation start.
    assertions: usize,
}

/// Data needed to run a registered script inside another one, after dropping
/// the Canopy borrow.
pub struct NestedRun {
    /// Script host that owns the retained runtime.
    pub(crate) host: script::LuauHost,
    /// Node origin of the nested run.
    pub(crate) root_id: NodeId,
    /// Compiled script id.
    pub(crate) script_id: script::ScriptId,
    /// Origin recorded in the script journal.
    origin: ScriptOrigin,
    /// Source text recorded in the script journal.
    source: String,
    /// Journal baseline captured before the nested run.
    baseline: ScriptJournalBaseline,
}

/// Typed source of one script-journal entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptOrigin {
    /// Top-level application evaluation.
    Eval,
    /// A builder script file loaded from a path.
    ScriptFile(String),
    /// Application or mounted startup source.
    Startup(String),
    /// A named builder script.
    Build(String),
    /// Widget default-binding source.
    DefaultBindings(String),
}

impl fmt::Display for ScriptOrigin {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Eval => formatter.write_str("eval"),
            Self::ScriptFile(value) => write!(formatter, "script-file:{value}"),
            Self::Startup(value) => write!(formatter, "startup:{value}"),
            Self::Build(value) => write!(formatter, "build:{value}"),
            Self::DefaultBindings(value) => write!(formatter, "default-bindings:{value}"),
        }
    }
}

/// Record of one script evaluation.
#[derive(Debug, Clone)]
pub struct ScriptJournalEntry {
    /// Monotonic journal id.
    pub id: u64,
    /// Where the source came from.
    pub origin: ScriptOrigin,
    /// Evaluated source text.
    pub source: String,
    /// Whether the evaluation completed successfully.
    pub ok: bool,
    /// Error message when `ok` is false.
    pub error: Option<String>,
    /// Logs emitted by the script.
    pub logs: Vec<String>,
    /// Assertions emitted by the script.
    pub assertions: Vec<script::ScriptAssertion>,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u64,
}

impl Canopy {
    /// Evaluate a Luau source string at the root and return its value.
    ///
    /// The synchronous caller restrictions of [`Self::eval`] apply.
    #[cfg(any(test, feature = "testing"))]
    pub fn eval_script(&mut self, source: &str) -> Result<ArgValue> {
        self.eval(EvalRequest::new(source))?.into_result()
    }

    /// Run app, user, and project startup scripts once, during the first
    /// frame preparation.
    pub(super) fn run_startup_scripts(&mut self) -> Result<()> {
        self.driver.startup = Startup::Ran;
        let host = self.script.host.clone();
        if self.script.finalized.is_none() {
            return Err(not_finalized());
        }
        let startup_scripts = self
            .script
            .startup_scripts
            .iter()
            .map(|script| {
                let id = script.compiled.ok_or_else(not_finalized)?;
                Ok((script.name.clone(), script.source.clone(), id))
            })
            .collect::<Result<Vec<_>>>()?;
        for (name, source, script_id) in startup_scripts {
            self.run_startup_attempt(ScriptOrigin::Startup(name), &source, script_id)?;
        }
        for module in self.script.module_roots.startup_modules() {
            let mounted_source = self
                .script
                .module_source()
                .ok_or_else(|| {
                    error::Error::Invalid(
                        "startup modules require a finalized filesystem source".into(),
                    )
                })?
                .source_for_path(&module.path)
                .map_err(|err| {
                    error::Error::Invalid(format!(
                        "{} startup script read failed: {err}",
                        module.namespace.name()
                    ))
                })?;
            let mounted_source = mounted_source.source();
            let source = mounted_source
                .as_str()
                .expect("filesystem sources are validated as UTF-8")
                .to_string();
            let module_id = mounted_source.id().clone();
            let script_id = host.compile_startup_source(mounted_source)?;
            self.run_startup_attempt(
                ScriptOrigin::Startup(module_id.to_string()),
                &source,
                script_id,
            )?;
        }
        Ok(())
    }

    /// Execute one startup script with callback and binding rollback.
    fn run_startup_attempt(
        &mut self,
        origin: ScriptOrigin,
        source: &str,
        script_id: script::ScriptId,
    ) -> Result<()> {
        let attempt = self.begin_startup_attempt();
        let baseline = self.begin_script_journal();
        let host = self.script.host.clone();
        let result = host.execute(self, self.core.root, script_id).map(|_| ());
        self.record_script_journal(origin, source, baseline, &result);
        if result.is_ok() {
            self.commit_startup_attempt();
        } else {
            self.rollback_startup_attempt(attempt);
        }
        result
    }

    /// Snapshot registries and begin deferring callback releases.
    fn begin_startup_attempt(&mut self) -> StartupAttempt {
        debug_assert!(self.script.deferred_binding_releases.is_none());
        let attempt = StartupAttempt {
            bindings: self.core.input_map.snapshot(),
            hooks: self.script.host.on_start_hooks(),
        };
        self.script.deferred_binding_releases = Some(Vec::new());
        attempt
    }

    /// Commit a startup attempt and release targets it replaced or removed.
    fn commit_startup_attempt(&mut self) {
        let releases = self
            .script
            .deferred_binding_releases
            .take()
            .unwrap_or_default();
        for id in releases {
            self.release_binding_target(id);
        }
    }

    /// Restore registries after a failed startup attempt and release only its
    /// callbacks.
    fn rollback_startup_attempt(&mut self, attempt: StartupAttempt) {
        // The attempt still binds a callback, or it removed the last binding
        // of one, whose release then waits for a commit. The restored bindings
        // keep theirs.
        let mut callbacks = self
            .script
            .deferred_binding_releases
            .take()
            .unwrap_or_default();
        callbacks.extend(self.core.input_map.callbacks());
        self.core.input_map.restore(attempt.bindings);
        for id in callbacks {
            self.release_binding_target(id);
        }

        // A frame that the attempt prepared ran and released the earlier
        // functions, so only those that still wait stay.
        let baseline_hooks = attempt.hooks.into_iter().collect::<HashSet<_>>();
        let (waiting, added) = self
            .script
            .host
            .drain_on_start_hooks()
            .into_iter()
            .partition(|hook| baseline_hooks.contains(hook));
        self.script.host.set_on_start_hooks(waiting);
        for hook in added {
            self.script.host.release_function(hook);
        }
    }

    /// Return registered fixture metadata in stable name order.
    pub fn fixture_infos(&self) -> Vec<FixtureInfo> {
        let mut fixtures = self
            .script
            .fixtures
            .values()
            .map(Fixture::info)
            .collect::<Vec<_>>();
        fixtures.sort_by(|left, right| left.name.cmp(&right.name));
        fixtures
    }

    /// Apply a named fixture to the current app instance.
    ///
    /// An unknown name is an error that lists the registered names. When the
    /// fixture fails, what it did stays.
    pub fn apply_fixture(&mut self, name: &str) -> Result<()> {
        let Some(fixture) = self.script.fixtures.get(name) else {
            return Err(self.unknown_fixture(name));
        };
        let setup = Arc::clone(&fixture.setup);
        setup(self)?;
        self.script.applied_fixture = Some(name.to_owned());
        self.core.invalidate(crate::Invalidation::Paint);
        Ok(())
    }

    /// Return the name of the fixture that was applied last, by the
    /// application, a tool, or a script. A fixture that failed does not count.
    pub fn applied_fixture(&self) -> Option<&str> {
        self.script.applied_fixture.as_deref()
    }

    /// Return the error for a fixture name that is not registered.
    fn unknown_fixture(&self, name: &str) -> error::Error {
        let names: Vec<String> = self
            .fixture_infos()
            .into_iter()
            .map(|fixture| fixture.name)
            .collect();
        let known = if names.is_empty() {
            "the application registers none".to_owned()
        } else {
            format!("the fixtures are {}", names.join(", "))
        };
        error::Error::NotFound(format!("fixture `{name}`; {known}"))
    }

    /// Type-check a named Luau source against the finalized app API.
    pub fn check_script(
        &mut self,
        source_name: &str,
        source: &str,
    ) -> Result<script::ScriptCheckResult> {
        self.script.host.check_script(source_name, source)
    }

    /// Drain and return log lines recorded outside a top-level evaluation,
    /// such as by binding callbacks.
    #[cfg(any(test, feature = "testing"))]
    pub fn take_script_logs(&mut self) -> Vec<String> {
        self.script.host.take_logs()
    }

    /// Return the in-memory script evaluation journal.
    ///
    /// The journal retains the most recent entries up to the configured limit.
    /// Entry ids are monotonic and never reused, so a first id greater than
    /// one indicates that older entries were evicted or cleared.
    pub fn script_journal(&self) -> &[ScriptJournalEntry] {
        &self.journal.entries
    }

    /// Evaluate a Luau config file during builder setup.
    pub(super) fn run_config(&mut self, path: &FsPath) -> Result<()> {
        let baseline = self.begin_script_journal();
        let source = fs::read_to_string(path)
            .map_err(|err| error::Error::Invalid(format!("config read failed: {err}")))?;
        let result = (|| {
            let mounted_source = match self.script.module_source() {
                Some(mounts) => match mounts.source_for_path(path) {
                    Ok(source) => Some(source),
                    Err(DirectoryMountsError::OutsideRoots { .. }) => None,
                    Err(error) => {
                        return Err(error::Error::Invalid(format!(
                            "config path is invalid for script module roots: {error}"
                        )));
                    }
                },
                None => None,
            };
            let script_id = match mounted_source {
                Some(source) => self.script.host.compile_source(source.source())?,
                None => self.script.host.compile(&source)?,
            };
            let host = self.script.host.clone();
            host.execute(self, self.core.root, script_id).map(|_| ())
        })();
        self.record_script_journal(
            ScriptOrigin::ScriptFile(path.display().to_string()),
            &source,
            baseline,
            &result,
        );
        result
    }

    /// Finalize the script API surface for the consuming builder.
    ///
    /// A failure is final: the builder drops the application it was
    /// finalizing.
    pub(super) fn finalize_api(&mut self) -> Result<()> {
        let module_source = self.script.module_roots.module_source().map_err(|error| {
            error::Error::Invalid(format!("script module roots are invalid: {error}"))
        })?;
        let surface_source = module_source
            .as_ref()
            .map(|source| Arc::clone(source) as Arc<dyn SourceProvider>);
        let default_binding_owners = self.default_binding_owners();
        let definitions = self.script.host.prepare_finalize(
            &self.core.commands,
            &default_binding_owners,
            surface_source,
            &self.fixture_infos(),
            self.core.input_map.intents(),
        )?;
        self.validate_script_module_declarations(module_source.as_ref())?;
        self.compile_registered_default_bindings()?;
        self.compile_default_config()?;
        self.compile_registered_startup_scripts()?;
        self.script.host.publish_finalize()?;
        self.script.finalized = Some(Finalized {
            api_text: definitions,
            module_source,
        });
        Ok(())
    }

    /// Return the rendered Luau definition file for a ready app.
    pub fn script_api(&self) -> Result<&str> {
        self.script
            .finalized
            .as_ref()
            .map(|finalized| finalized.api_text.as_str())
            .ok_or_else(not_finalized)
    }

    /// Prepare the default bindings of `owner` for a nested run, which
    /// [`Self::end_nested_run`] ends.
    pub(crate) fn begin_default_bindings(&self, owner: &str) -> Result<NestedRun> {
        let script = self.script.default_bindings.get(owner).ok_or_else(|| {
            error::Error::NotFound(format!("default bindings not registered for owner {owner}"))
        })?;
        self.nested_run(script, ScriptOrigin::DefaultBindings(owner.to_owned()))
    }

    /// Prepare the default configuration for a nested run, which
    /// [`Self::end_default_config`] ends. It cannot begin again before then.
    pub(crate) fn begin_default_config(&mut self) -> Result<NestedRun> {
        let script = self.script.default_config.as_ref().ok_or_else(|| {
            error::Error::Invalid("this application registers no default configuration".into())
        })?;
        if self.script.default_config_running {
            return Err(error::Error::Invalid(
                "the default configuration cannot run itself".into(),
            ));
        }
        let origin = ScriptOrigin::Startup(DEFAULT_CONFIG_NAME.to_owned());
        let run = self.nested_run(script, origin)?;
        self.script.default_config_running = true;
        Ok(run)
    }

    /// Prepare `script` for a run inside the current one.
    fn nested_run(&self, script: &RegisteredScript, origin: ScriptOrigin) -> Result<NestedRun> {
        let script_id = script
            .compiled
            .filter(|_| self.script.finalized.is_some())
            .ok_or_else(not_finalized)?;
        Ok(NestedRun {
            host: self.script.host.clone(),
            root_id: self.core.root,
            script_id,
            origin,
            source: script.source.clone(),
            baseline: self.begin_script_journal(),
        })
    }

    /// Record a nested run in the journal once it completes.
    pub(crate) fn end_nested_run(&mut self, run: NestedRun, result: &Result<()>) {
        self.record_script_journal(run.origin, &run.source, run.baseline, result);
    }

    /// Record a run of the default configuration once it completes, so that it
    /// can run again.
    pub(crate) fn end_default_config(&mut self, run: NestedRun, result: &Result<()>) {
        self.script.default_config_running = false;
        self.end_nested_run(run, result);
    }

    /// Validate paired `.luau`/`.d.luau` modules under persistent roots.
    fn validate_script_module_declarations(
        &self,
        module_source: Option<&Arc<script::ScriptModuleSource>>,
    ) -> Result<()> {
        let Some(surface) = self.script.host.surface() else {
            return Ok(());
        };
        let mut failures = Vec::new();
        for pair in self.script_declaration_pairs(module_source)? {
            let implementation_source =
                fs::read_to_string(&pair.implementation_path).map_err(|err| {
                    error::Error::Invalid(format!(
                        "script implementation read failed for {}: {err}",
                        pair.implementation_path.display()
                    ))
                })?;
            let declaration_source = fs::read_to_string(&pair.declaration_path).map_err(|err| {
                error::Error::Invalid(format!(
                    "script declaration read failed for {}: {err}",
                    pair.declaration_path.display()
                ))
            })?;
            let check = surface.check_conformance(&implementation_source, &declaration_source);
            if check.is_ok() {
                continue;
            }
            let result = script::ScriptCheckResult::from_diagnostics(
                check
                    .diagnostics()
                    .views()
                    .map(|diagnostic| {
                        script::diagnostic_to_script(
                            Some(pair.implementation_path.display().to_string()),
                            diagnostic,
                        )
                    })
                    .collect(),
            );
            failures.push(format!(
                "{}:\n{}",
                pair.declaration_path.display(),
                result.format_diagnostics()
            ));
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(error::Error::Parse(error::ParseError::new(
                failures.join("\n"),
            )))
        }
    }

    /// Return paired implementation/declaration modules under configured roots.
    fn script_declaration_pairs(
        &self,
        module_source: Option<&Arc<script::ScriptModuleSource>>,
    ) -> Result<Vec<ScriptDeclarationPair>> {
        let mut pairs = Vec::new();
        for root in [
            self.script.module_roots.user_root(),
            self.script.module_roots.project_root(),
        ]
        .into_iter()
        .flatten()
        {
            let source =
                module_source.expect("configured roots have a finalized filesystem source");
            collect_script_declaration_pairs(source, root, &mut pairs)?;
        }
        Ok(pairs)
    }

    /// Begin a journaled script evaluation and capture its diagnostics
    /// baseline.
    pub(super) fn begin_script_journal(&self) -> ScriptJournalBaseline {
        // Top-level evaluations clear diagnostics on entry, so their baseline
        // is empty; nested evaluations record only what they add.
        let (logs, assertions) = if script::in_live_scope(self) {
            self.script.host.diagnostics_counts()
        } else {
            (0, 0)
        };
        ScriptJournalBaseline {
            started: self.now(),
            logs,
            assertions,
        }
    }

    /// Append a script evaluation to the in-memory journal.
    pub(super) fn record_script_journal<T>(
        &mut self,
        origin: ScriptOrigin,
        source: &str,
        baseline: ScriptJournalBaseline,
        result: &Result<T>,
    ) {
        let mut logs = self.script.host.logs();
        let logs = logs.split_off(baseline.logs.min(logs.len()));
        let mut assertions = self.script.host.assertions();
        let assertions = assertions.split_off(baseline.assertions.min(assertions.len()));
        self.push_journal_entry(origin, source, baseline.started, result, logs, assertions);
    }

    /// Append a top-level evaluation to the journal, with the logs and the
    /// assertions that its own invocation collected. The journal keeps no
    /// shots.
    pub(super) fn record_eval_journal<T>(
        &mut self,
        source: &str,
        started: Instant,
        result: &Result<T>,
        output: &script::ScriptOutput,
    ) {
        self.push_journal_entry(
            ScriptOrigin::Eval,
            source,
            started,
            result,
            output.logs.clone(),
            output.assertions.clone(),
        );
    }

    /// Append one entry to the journal, for a script that ran from `started`
    /// until now.
    fn push_journal_entry<T>(
        &mut self,
        origin: ScriptOrigin,
        source: &str,
        started: Instant,
        result: &Result<T>,
        logs: Vec<String>,
        assertions: Vec<script::ScriptAssertion>,
    ) {
        let duration_ms = u64::try_from(self.now().saturating_duration_since(started).as_millis())
            .unwrap_or(u64::MAX);
        let id = self.journal.allocate_id();
        self.journal.push(ScriptJournalEntry {
            id,
            origin,
            source: source.to_string(),
            ok: result.is_ok(),
            error: result.as_ref().err().map(ToString::to_string),
            logs,
            assertions,
            duration_ms,
        });
    }

    /// Return the set of owners with registered default binding scripts.
    fn default_binding_owners(&self) -> BTreeSet<String> {
        self.script.default_bindings.keys().cloned().collect()
    }

    /// Compile the registered default binding scripts, in owner order, and
    /// keep each id with its registration.
    fn compile_registered_default_bindings(&mut self) -> Result<()> {
        let host = self.script.host.clone();
        let mut scripts = self.script.default_bindings.iter_mut().collect::<Vec<_>>();
        scripts.sort_by_key(|(owner, _)| owner.as_str());
        for (_, script) in scripts {
            script.compiled = Some(host.compile(&script.source)?);
        }
        Ok(())
    }

    /// Compile the default configuration under the contract of a startup
    /// script. An error in it fails the build, also when no script runs it.
    fn compile_default_config(&mut self) -> Result<()> {
        if let Some(script) = &mut self.script.default_config {
            script.compiled = Some(self.script.host.compile_startup_named(
                &script.source,
                format!("startup/{DEFAULT_CONFIG_NAME}").as_bytes(),
            )?);
        }
        Ok(())
    }

    /// Compile the registered startup scripts, in registration order, and
    /// keep each id with its registration.
    fn compile_registered_startup_scripts(&mut self) -> Result<()> {
        let host = self.script.host.clone();
        for script in &mut self.script.startup_scripts {
            script.compiled = Some(host.compile_startup_named(
                &script.source,
                format!("startup/{}", script.name).as_bytes(),
            )?);
        }
        Ok(())
    }

    /// Execute and release all queued startup hooks, in the live scope when one
    /// is active.
    pub(super) fn run_on_start_hooks(&mut self, scope: Option<&Scope<'_>>) -> Result<bool> {
        let host = self.script.host.clone();
        let mut ran = false;
        while host.has_on_start_hooks() {
            let hooks = host.drain_on_start_hooks();
            ran |= !hooks.is_empty();
            let mut hooks = hooks.into_iter();
            while let Some(hook) = hooks.next() {
                let root_id = self.core.root;
                let result = self.execute_binding_with_scope(root_id, hook, scope);
                host.release_function(hook);
                if let Err(error) = result {
                    for pending in hooks {
                        host.release_function(pending);
                    }
                    for queued in host.drain_on_start_hooks() {
                        host.release_function(queued);
                    }
                    return Err(error);
                }
            }
        }
        Ok(ran)
    }
}

/// Recursively collect adjacent `.luau` and `.d.luau` module pairs.
fn collect_script_declaration_pairs(
    source: &script::ScriptModuleSource,
    dir: &FsPath,
    pairs: &mut Vec<ScriptDeclarationPair>,
) -> Result<()> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)
        .map_err(|err| error::Error::Invalid(format!("script root scan failed: {err}")))?
    {
        let entry = entry
            .map_err(|err| error::Error::Invalid(format!("script root scan failed: {err}")))?;
        let path = entry.path();
        if path.is_dir() {
            collect_script_declaration_pairs(source, &path, pairs)?;
            continue;
        }
        let Some(implementation_path) = implementation_path_for_declaration(&path) else {
            continue;
        };
        if !implementation_path.is_file() {
            return Err(error::Error::Invalid(format!(
                "script declaration {} has no implementation sibling",
                path.display()
            )));
        }
        if source.module_id_for_path(&implementation_path).is_err() {
            return Err(error::Error::Invalid(format!(
                "script implementation {} is outside configured roots",
                implementation_path.display()
            )));
        }
        pairs.push(ScriptDeclarationPair {
            implementation_path,
            declaration_path: path,
        });
    }
    Ok(())
}

/// Return the implementation sibling for a declaration path.
fn implementation_path_for_declaration(path: &FsPath) -> Option<PathBuf> {
    let file_name = path.file_name()?.to_str()?;
    let stem = file_name.strip_suffix(".d.luau")?;
    Some(path.with_file_name(format!("{stem}.luau")))
}

/// The error of a request that needs `finalize_api()` first.
fn not_finalized() -> error::Error {
    error::Error::Invalid("script API is not finalized".to_string())
}
