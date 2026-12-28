//! Tests of the derives, the store, the files, and the panel together.

use std::{
    cell::{Cell, RefCell},
    fs,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::Command,
    rc::Rc,
    result::Result as StdResult,
    sync::mpsc,
    thread,
    time::Duration,
};

use canopy::{
    Context, Register, Setup, Widget,
    commands::{ArgValue, FromArgValue, ScriptEnum, ToArgValue, Variant},
    derive_commands,
    error::{Error, Result},
    geom::{Point, PointI32, Size},
    input::{
        Event,
        key::{self, Key},
        mouse,
    },
    layout::FrameMode,
    runtime::TurnInput,
    testing::harness::Harness,
};
use proptest::{
    collection::vec,
    prelude::{ProptestConfig, prop_assert},
    sample::select,
    test_runner::{RngAlgorithm, TestRng, TestRunner},
};

use crate::{
    AnyPath, Changes, Follower, GroupPath, Kind, LeafPath, OptionEnum, OptionFiles, OptionGroup,
    Options, Schema, Set, SetError, Store, Value,
    file::{Scope, display_path},
    model,
    store::{Backend, Cleared, Saved, Source, StoreError},
};

/// A sort order.
#[derive(OptionEnum, Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Order {
    /// Natural order.
    #[default]
    #[option(key = 'n')]
    Natural,
    /// By size.
    #[option(key = 's')]
    Size,
    /// By modification time.
    Modified,
}

/// A metadata column.
#[derive(OptionEnum, Clone, Copy, Debug, PartialEq, Eq)]
#[option(name = "ListingColumn")]
enum Column {
    /// The Git status.
    #[option(key = 'g')]
    Git,
    /// The size.
    #[option(key = 'z')]
    Size,
}

/// Listing options.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
struct Listing {
    /// Show hidden files.
    #[option(key = '.', label = "hidden files")]
    hidden: bool,
    /// How the listing sorts.
    #[option(key = 'o')]
    order: Order,
    /// Metadata columns.
    #[option(key = 'm', default = Set::all())]
    metadata: Set<Column>,
}

/// Diff options.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
struct Diff {
    /// Lines of context.
    #[option(key = 'c', min = 0, max = 20, default = 3)]
    context: u32,
    /// The tab width.
    #[option(min = 1, max = 16, default = 4)]
    tab_width: u32,
}

/// Program options.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
struct Programs {
    /// The editor argv.
    #[option(validate = nonempty)]
    editor: Option<Vec<String>>,
    /// State that is not an option.
    #[option(skip, default = 7)]
    runtime: u32,
}

/// Reject an empty argv.
#[allow(
    clippy::ref_option,
    reason = "validators take a reference to the field type"
)]
fn nonempty(argv: &Option<Vec<String>>) -> StdResult<(), String> {
    match argv {
        Some(argv) if argv.is_empty() => Err("an argv needs a program".into()),
        _ => Ok(()),
    }
}

/// Browser options, which the root flattens.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
struct Browser {
    /// Listing options.
    #[option(key = 'i')]
    listing: Listing,
}

/// The root of the test options.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
pub struct Root {
    /// Browser options.
    #[option(flatten)]
    browser: Browser,
    /// Diff options.
    #[option(key = 'd')]
    diff: Diff,
    /// Programs.
    #[option(key = 'p', global)]
    programs: Programs,
    /// A name.
    #[option(key = 'a')]
    name: String,
}

/// A widget that takes no part.
struct Blank;

impl Widget for Blank {}

/// Run `f` with a context.
fn with_context<R>(f: impl FnOnce(&mut dyn Context) -> Result<R>) -> R {
    let mut harness = Harness::new(Blank).expect("the harness builds");
    harness
        .with_root_widget_context(|_: &mut Blank, context| f(context))
        .expect("the closure succeeds")
}

/// Write an option file and return its path.
fn options_file(directory: &Path, text: &str) -> PathBuf {
    let file = directory.join("options.toml");
    fs::create_dir_all(directory).unwrap();
    fs::write(&file, text).unwrap();
    file
}

/// Make a pipe at `path`, in place of any file there.
pub fn make_pipe(path: &Path) {
    fs::remove_file(path).ok();
    let made = Command::new("mkfifo").arg(path).status().unwrap();
    assert!(made.success(), "mkfifo makes a pipe");
}

/// Run `f` on a thread, and fail if it does not return. An open of a pipe that
/// nothing writes to never does, and would hang the test.
pub fn bounded<R: Send + 'static>(f: impl FnOnce() -> R + Send + 'static) -> R {
    let (done, result) = mpsc::channel();
    thread::spawn(move || done.send(f()));
    result
        .recv_timeout(Duration::from_secs(10))
        .expect("the call returns")
}

/// The pace of a run, which is both an option and an argument.
#[derive(OptionEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum Pace {
    /// At full speed.
    #[option(key = 'f', label = "full speed")]
    Fast,
    /// At a steady pace.
    SlowAndSteady,
}

/// A widget with a command that takes an option enum.
struct Runner;

#[derive_commands]
impl Runner {
    /// Return the pace that a script gives.
    #[command]
    fn run(&self, pace: Pace) -> Pace {
        pace
    }
}

impl Widget for Runner {}

impl Register for Runner {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()
    }
}

#[test]
fn an_option_enum_is_a_script_enum() -> Result<()> {
    let variant = |name, label, key| Variant { name, label, key };
    assert_eq!(
        Pace::VARIANTS,
        [
            variant("fast", "full speed", Some('f')),
            variant("slow_and_steady", "slow and steady", None),
        ]
    );
    assert_eq!(Pace::ALL, [Pace::Fast, Pace::SlowAndSteady]);
    assert_eq!(Pace::from_name("FAST"), Some(Pace::Fast));
    assert_eq!(Pace::SlowAndSteady.label(), "slow and steady");

    let mut harness = Harness::builder(Runner)
        .register::<Runner>()
        .size(10, 1)
        .build()?;
    assert_eq!(
        harness
            .canopy
            .eval_script(r#"return runner.run("slow_and_steady")"#)?,
        ArgValue::String("slow_and_steady".into())
    );
    let api = harness.canopy.script_api()?;
    assert!(
        api.contains(r#"export type Pace = "fast" | "slow_and_steady""#),
        "{api}"
    );
    Ok(())
}

#[test]
fn the_schema_follows_the_declaration() {
    let schema = crate::Schema::of::<Root>();
    let paths: Vec<&str> = schema
        .leaves()
        .iter()
        .map(|(path, _)| path.as_str())
        .collect();
    assert_eq!(
        paths,
        [
            "listing.hidden",
            "listing.order",
            "listing.metadata",
            "diff.context",
            "diff.tab_width",
            "programs.editor",
            "name",
        ]
    );
    let hidden = schema.leaf("listing.hidden").unwrap();
    assert_eq!(hidden.label, "hidden files");
    assert_eq!(hidden.help, "Show hidden files.");
    assert_eq!(hidden.key, Some('.'));
    assert!(schema.leaf("programs.editor").unwrap().global);
    assert!(schema.leaf("programs.editor").unwrap().optional);
    assert_eq!(
        schema.leaf("diff.context").unwrap().kind,
        Kind::Int {
            min: 0,
            max: 20,
            step: 1
        }
    );
    assert_eq!(schema.leaf("diff.tab_width").unwrap().label, "tab width");
    assert_eq!(schema.group("listing").unwrap().key, Some('i'));
    assert!(
        schema.key_problems().is_empty(),
        "{:?}",
        schema.key_problems()
    );
    assert_eq!(Order::Size.name(), "size");
    assert_eq!(Order::from_name("MODIFIED"), Some(Order::Modified));
    assert_eq!(Order::Modified.label(), "modified");
    assert_eq!(Order::TYPE_NAME, "Order");
    assert_eq!(Column::TYPE_NAME, "ListingColumn");
}

/// Options that a root flattens beside an option with the same key.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
struct Shared {
    /// Wrap long lines.
    #[option(key = 'w')]
    wrap: bool,
}

/// A root whose own key clashes with one of a flattened group.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
struct Clashing {
    /// Shared options.
    #[option(flatten)]
    shared: Shared,
    /// Show the width.
    #[option(key = 'w')]
    width: bool,
}

#[test]
fn regression_a_key_clash_at_the_root_names_both_options() {
    assert_eq!(
        Schema::of::<Clashing>().key_problems(),
        ["wrap: the key 'w' is already used by width"]
    );
}

/// Options with a field that a Rust keyword names.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
struct Filter {
    /// Show one type of entry.
    r#type: bool,
}

#[test]
fn regression_a_field_that_a_keyword_names_has_a_plain_path() {
    let schema = Schema::of::<Filter>();
    let leaf = schema.leaf("type").expect("the path has no r#");
    assert_eq!((leaf.name, leaf.label), ("type", "type"));
    let mut filter = Filter::default();
    filter.set("type", &Value::Bool(true)).unwrap();
    assert!(filter.r#type);
}

#[test]
fn defaults_paths_and_checks() {
    let mut root = Root::default();
    assert_eq!(root.diff.context, 3);
    assert_eq!(root.programs.runtime, 7);
    assert!(root.browser.listing.metadata.is_full());
    assert_eq!(
        root.get("listing.metadata"),
        Some(Value::Set(vec!["git".into(), "size".into()]))
    );
    assert_eq!(root.get("programs.editor"), Some(Value::Unset));
    root.set("listing.order", &Value::Choice("size".into()))
        .unwrap();
    assert_eq!(root.browser.listing.order, Order::Size);
    root.set("diff.tab_width", &Value::Int(8)).unwrap();
    assert_eq!(root.diff.tab_width, 8);
    assert!(matches!(
        root.set("diff.context", &Value::Int(30)),
        Err(SetError::Invalid(_))
    ));
    assert!(matches!(
        root.set("programs.editor", &Value::List(Vec::new())),
        Err(SetError::Invalid(_))
    ));
    // A choice is refused in the words that a command uses for its argument.
    assert_eq!(
        root.set("listing.order", &Value::Choice("sideways".into())),
        Err(SetError::Invalid(
            "unknown value `sideways`; expected one of natural, size, modified".into()
        ))
    );
    assert_eq!(
        root.set("listing.nothing", &Value::Bool(true)),
        Err(SetError::UnknownPath)
    );
    let mut changed = Vec::new();
    Root::default().changed(&root, "", &mut changed);
    assert_eq!(changed, ["listing.order", "diff.tab_width"]);
}

#[test]
fn layers_merge_and_report_their_sources() {
    let root = tempfile::tempdir().unwrap();
    let global = options_file(
        &root.path().join("global"),
        "[listing]\nhidden = true\norder = \"modified\"\n[programs]\neditor = [\"vi\"]\n",
    );
    let local = options_file(
        &root.path().join("local"),
        "# mine\n[listing]\nhidden = false\n[diff]\ncontext = 5\nbogus = 1\n[programs]\neditor = [\"evil\"]\n",
    );
    let store: Store<Root> = Store::load(&OptionFiles {
        global: Some(global),
        locals: vec![local.clone()],
        local_target: Some(local.clone()),
    });
    let warnings = store.backend().take_warnings();
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(
        warnings[0].contains("diff.bogus: unknown option"),
        "{warnings:?}"
    );
    assert!(warnings[1].contains("global file"), "{warnings:?}");
    let current = store.current();
    assert!(!current.browser.listing.hidden);
    assert_eq!(current.browser.listing.order, Order::Modified);
    assert_eq!(current.diff.context, 5);
    assert_eq!(current.programs.editor, Some(vec!["vi".to_string()]));
    let backend = store.backend();
    assert_eq!(
        backend.source("listing.hidden"),
        Source::File {
            path: local,
            scope: Scope::Local
        }
    );
    assert_eq!(backend.source("diff.tab_width"), Source::Default);
}

#[test]
fn saves_clears_and_reverts_write_the_right_files() {
    let root = tempfile::tempdir().unwrap();
    let global = options_file(&root.path().join("global"), "[listing]\nhidden = true\n");
    let local = options_file(
        &root.path().join("local"),
        "# keep this comment\n[listing]\nhidden = false\n[diff]\ncontext = 5\n",
    );
    let store: Store<Root> = Store::load(&OptionFiles {
        global: Some(global.clone()),
        locals: vec![local.clone()],
        local_target: Some(local.clone()),
    });
    let backend = store.backend();
    with_context(|context| {
        backend
            .set(context, "listing.order", Value::Choice("size".into()))?
            .unwrap();
        assert_eq!(backend.source("listing.order"), Source::Live);
        assert_eq!(
            backend.saved("listing.order"),
            Some(Value::Choice("natural".into()))
        );

        // A global save writes the live value, and the value is saved.
        let file = backend.save(context, Scope::Global)?.unwrap();
        assert_eq!(file, Saved::Written(global.clone()));
        assert!(!backend.has_live_at(""));
        let text = fs::read_to_string(&global).unwrap();
        assert!(text.contains("order = \"size\""), "{text}");

        // A local file hides a global save, so the value stays live.
        backend
            .set(context, "listing.hidden", Value::Bool(true))?
            .unwrap();
        backend.save(context, Scope::Global)?.unwrap();
        assert_eq!(backend.source("listing.hidden"), Source::Live);

        // A local save of a value equal to the layers below removes its key.
        backend.save(context, Scope::Local)?.unwrap();
        assert!(!backend.has_live_at(""));
        let text = fs::read_to_string(&local).unwrap();
        assert!(text.contains("# keep this comment"), "{text}");
        assert!(!text.contains("hidden"), "{text}");
        assert_eq!(backend.get("listing.hidden"), Some(Value::Bool(true)));

        // A global-only leaf does not go to a local file.
        backend
            .set(context, "programs.editor", Value::List(vec!["vim".into()]))?
            .unwrap();
        let saved = backend.save(context, Scope::Local)?.unwrap();
        assert_eq!(saved, Saved::Nothing);
        assert_eq!(backend.source("programs.editor"), Source::Live);
        backend.revert(context, Some("programs.editor"))?;
        assert_eq!(backend.get("programs.editor"), Some(Value::Unset));

        // Clear removes the nearest file's key.
        assert_eq!(
            backend.clear(context, "diff.context")?.unwrap(),
            Cleared::Done(Some(local.clone()))
        );
        assert_eq!(backend.get("diff.context"), Some(Value::Int(3)));
        assert_eq!(
            backend.clear(context, "diff.context")?.unwrap(),
            Cleared::Done(None)
        );
        Ok(())
    });
}

#[test]
fn saves_refuse_to_write_over_a_broken_file() {
    let root = tempfile::tempdir().unwrap();
    let global = options_file(&root.path().join("global"), "[unclosed");
    let store: Store<Root> = Store::load(&OptionFiles {
        global: Some(global.clone()),
        ..OptionFiles::default()
    });
    assert_eq!(store.backend().take_warnings().len(), 1);
    let backend = store.backend();
    with_context(|context| {
        backend
            .set(context, "name", Value::Text("x".into()))?
            .unwrap();
        assert!(backend.save(context, Scope::Global)?.is_err());
        assert!(backend.save(context, Scope::Local)?.is_err());
        Ok(())
    });
    assert_eq!(fs::read_to_string(&global).unwrap(), "[unclosed");
}

/// Load a store from a file that sets the name, put a pipe in place of the
/// file, and return the error of `change`.
fn error_over_a_pipe(
    change: fn(&dyn Backend, &mut dyn Context) -> Result<Option<StoreError>>,
) -> String {
    bounded(move || {
        let root = tempfile::tempdir().unwrap();
        let global = options_file(root.path(), "name = \"x\"\n");
        let store: Store<Root> = Store::load(&OptionFiles {
            global: Some(global.clone()),
            ..OptionFiles::default()
        });
        make_pipe(&global);
        let error = with_context(|context| change(&*store.backend(), context));
        error.expect("the file is a pipe").to_string()
    })
}

#[test]
fn regression_a_save_over_a_pipe_is_an_error() {
    let error = error_over_a_pipe(|backend, context| {
        backend
            .set(context, "name", Value::Text("y".into()))?
            .unwrap();
        Ok(backend.save(context, Scope::Global)?.err())
    });
    assert!(error.ends_with(": not a regular file"), "{error}");
}

#[test]
fn regression_a_clear_over_a_pipe_is_an_error() {
    let error = error_over_a_pipe(|backend, context| Ok(backend.clear(context, "name")?.err()));
    assert!(error.ends_with(": not a regular file"), "{error}");
}

#[test]
fn a_link_to_dev_null_is_an_empty_file() {
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("options.toml");
    symlink("/dev/null", &global).unwrap();
    let local = options_file(&root.path().join("local"), "[listing]\nhidden = true\n");
    let store: Store<Root> = Store::load(&OptionFiles {
        global: Some(global.clone()),
        locals: vec![local],
        local_target: None,
    });
    let backend = store.backend();
    assert_eq!(backend.take_warnings(), Vec::<String>::new());
    with_context(|context| {
        assert_eq!(backend.clear(context, "name")?, Ok(Cleared::Done(None)));
        // The value is the default, so the save only removes its entry.
        backend
            .set(context, "listing.hidden", Value::Bool(false))?
            .unwrap();
        assert_eq!(backend.save(context, Scope::Global)?, Ok(Saved::Nothing));
        // A user who can make files in /dev would replace the device itself.
        if tempfile::tempfile_in("/dev").is_err() {
            backend
                .set(context, "name", Value::Text("y".into()))?
                .unwrap();
            let failed = backend.save(context, Scope::Global)?;
            assert!(matches!(failed, Err(StoreError::File(_))), "{failed:?}");
        }
        Ok(())
    });
    assert_eq!(fs::read_link(&global).unwrap(), Path::new("/dev/null"));
}

#[test]
fn handles_narrow_notify_and_queue_writes() {
    let store: Store<Root> = Store::default();
    let root = store.handle();
    let browser = root.narrow("", |root| &root.browser, |root| &mut root.browser);
    let listing = browser.narrow(
        "listing",
        |browser| &browser.listing,
        |browser| &mut browser.listing,
    );
    assert_eq!(listing.prefix(), "listing");
    let heard: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
    let log = Rc::clone(&heard);
    let writer = listing.clone();
    listing.subscribe("", move |context, listing, changes: &Changes| {
        log.borrow_mut().push(changes.paths().to_vec());
        // A write during a notification waits for the notification to end.
        if listing.hidden && listing.order == Order::Natural {
            writer.update(context, |listing| listing.order = Order::Size)?;
        }
        Ok(())
    });
    let failing = Rc::new(RefCell::new(0));
    let count = Rc::clone(&failing);
    root.subscribe("diff", move |_, _, _| {
        *count.borrow_mut() += 1;
        Err(Error::Invalid("fails".into()))
    });
    with_context(|context| {
        listing.update(context, |listing| listing.hidden = true)?;
        assert_eq!(
            *heard.borrow(),
            vec![
                vec!["listing.hidden".to_string()],
                vec!["listing.order".to_string()]
            ]
        );
        assert_eq!(listing.get().order, Order::Size);
        // A write that changes nothing notifies no one.
        listing.update(context, |listing| listing.hidden = true)?;
        assert_eq!(heard.borrow().len(), 2);
        // A failed callback still lets the write commit.
        root.update(context, |root| root.diff.context = 9)?;
        assert_eq!(*failing.borrow(), 1);
        assert_eq!(root.get().diff.context, 9);
        Ok(())
    });
    let snapshot = listing.get();
    thread::spawn(move || assert!(snapshot.hidden))
        .join()
        .unwrap();
}

#[test]
fn standalone_followers_keep_separate_stores() {
    let mut first = Follower::<Root>::standalone();
    let second = Follower::<Root>::standalone();
    assert_eq!(*first.applied(), Root::default());
    with_context(|context| first.write(context, |root| root.diff.context = 7));
    assert_eq!(first.take_change().unwrap().1.diff.context, 7);
    assert_eq!(*second.applied(), Root::default());
    assert!(!second.live_at(""));
}

#[test]
fn typed_writes_are_checked() {
    let store: Store<Root> = Store::default();
    let root = store.handle();
    with_context(|context| {
        root.update(context, |root| root.diff.context = 99)?;
        Ok(())
    });
    assert_eq!(root.get().diff.context, 3);
}

/// A root that hosts the options of `store` over a blank application.
fn options_harness(store: &Store<Root>) -> Harness {
    open_harness(store, 24)
}

/// A root that hosts the options of `store` over a blank application, on a
/// screen of `height` lines. The panel keeps 4 of them for its frame and the
/// margin.
fn open_harness<T: OptionGroup + Send + Sync>(store: &Store<T>, height: u32) -> Harness {
    Harness::builder(Options::new(store, Blank))
        .register::<Options<T>>()
        .size(80, height)
        .frame_mode(FrameMode::Glyphs)
        .build()
        .expect("the harness builds")
}

/// Return whether the options panel is open.
fn panel_open(harness: &mut Harness) -> bool {
    let open = harness.canopy.eval_script("return options.is_open()");
    open.unwrap() == ArgValue::Bool(true)
}

/// Decode the path of an option of the test root, as a command does.
fn leaf(path: &str) -> LeafPath<Root> {
    LeafPath::from_arg_value(&path.to_arg_value()).expect("the root has the option")
}

/// Render, then return the screen as text.
fn screen(harness: &mut Harness) -> String {
    harness.render().unwrap();
    harness.screen()
}

/// Send keys by their specs.
fn keys(harness: &mut Harness, specs: &[&str]) {
    for spec in specs {
        harness.key(Key::parse_spec(spec).unwrap()).unwrap();
    }
}

/// Send a mouse action at a cell of the screen, with the left button for one
/// that has a button.
fn point(harness: &mut Harness, action: mouse::Action, x: u32, y: u32) {
    let button = match action {
        mouse::Action::Down | mouse::Action::Up | mouse::Action::Drag => mouse::Button::Left,
        _ => mouse::Button::None,
    };
    let event = mouse::MouseEvent {
        offset: None,
        action,
        button,
        modifiers: key::Empty,
        location: PointI32::try_from(Point::new(x, y)).unwrap(),
    };
    harness.mouse(event).unwrap();
}

/// Turn the wheel down `steps` times over the middle of the panel.
fn wheel_down(harness: &mut Harness, steps: usize) {
    let height = u32::try_from(harness.screen().lines().count()).unwrap();
    for _ in 0..steps {
        point(harness, mouse::Action::ScrollDown, 40, height / 2);
    }
}

#[test]
fn script_commands_read_and_write_options() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    harness
        .script(
            r#"
            options.set("listing.order", "size")
            options.toggle("listing.hidden")
            options.cycle("diff.context", 2)
            options.set_default("name", "start")
            canopy.assert(options.get("listing.order") == "size")
            canopy.assert(options.get("listing.hidden") == true)
            canopy.assert(options.get("diff.context") == 5)
            canopy.assert(options.get("name") == "start")
            canopy.assert(options.source("name") == "default")
            canopy.assert(options.source("listing.order") == "live")
            canopy.assert(options.get("programs.editor") == nil)
            options.revert()
            canopy.assert(options.get("listing.order") == "natural")
            "#,
        )
        .unwrap();
    let error = harness
        .script(r#"options.set("listing.hidden", 3)"#)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("listing.hidden: expected a bool"),
        "{error}"
    );
    let error = harness
        .script(r#"options.toggle("listing.order")"#)
        .unwrap_err();
    assert!(error.to_string().contains("not a bool"), "{error}");
    let error = harness
        .script(r#"options.set("diff.context", "x")"#)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("diff.context: expected an integer"),
        "{error}"
    );
    let error = harness
        .script(r#"options.set_default("name", 3)"#)
        .unwrap_err();
    assert!(
        error.to_string().contains("name: expected a text"),
        "{error}"
    );
    // The checker knows the scopes, so an unknown one never runs.
    let api = harness.canopy.script_api().unwrap();
    for declaration in [
        r#"type Scope = "global" | "local""#,
        "save: (scope: Scope) -> string?",
    ] {
        assert!(api.contains(declaration), "{declaration}");
    }
    let value = harness
        .with_root_widget(|options: &mut Options<Root>| options.get(leaf("listing.metadata")));
    assert_eq!(
        value,
        ArgValue::Array(vec![
            ArgValue::String("git".into()),
            ArgValue::String("size".into())
        ])
    );
}

/// Decode `path` as `P`, and return its text back, or the error.
fn decoded<P: FromArgValue + ToArgValue>(path: impl ToArgValue) -> StdResult<ArgValue, String> {
    P::from_arg_value(&path.to_arg_value())
        .map(ToArgValue::to_arg_value)
        .map_err(|error| error.at("path").to_string())
}

#[test]
fn a_path_decodes_only_when_the_options_have_it() {
    let refusal = |message: &str| {
        Err(format!(
            "conversion error for parameter `path`: unknown {message}"
        ))
    };
    let taken = |path: &str| Ok(path.to_arg_value());

    // The path of an option in a flattened group has no name of that group.
    assert_eq!(
        decoded::<LeafPath<Root>>("listing.hidden"),
        taken("listing.hidden")
    );
    assert_eq!(decoded::<LeafPath<Root>>("name"), taken("name"));
    for path in ["listing", "browser.listing.hidden", "Name", "name.", ""] {
        let message = format!("option `{path}`");
        assert_eq!(decoded::<LeafPath<Root>>(path), refusal(&message));
    }

    // The root is no group path: it has no name.
    assert_eq!(decoded::<GroupPath<Root>>("listing"), taken("listing"));
    for path in ["listing.hidden", "listing.", ""] {
        let message = format!("option group `{path}`");
        assert_eq!(decoded::<GroupPath<Root>>(path), refusal(&message));
    }

    assert_eq!(decoded::<AnyPath<Root>>("listing"), taken("listing"));
    assert_eq!(
        decoded::<AnyPath<Root>>("listing.hidden"),
        taken("listing.hidden")
    );
    assert_eq!(
        decoded::<AnyPath<Root>>("nope"),
        refusal("option or group `nope`")
    );

    assert_eq!(
        decoded::<LeafPath<Root>>(3_i64),
        Err("type mismatch for parameter `path`: expected String, got Int".into())
    );
}

#[test]
fn the_script_api_declares_the_paths_of_the_options() {
    let harness = options_harness(&Store::default());
    let api = harness.canopy.script_api().unwrap();
    for declaration in [
        r#"type OptionPath = "listing.hidden" | "listing.order" | "listing.metadata" | "diff.context" | "diff.tab_width" | "programs.editor" | "name""#,
        r#"type OptionGroupPath = "listing" | "diff" | "programs""#,
        "get: (path: OptionPath) -> any",
        "set: (path: OptionPath, value: any) -> ()",
        "set_default: (path: OptionPath, value: any) -> ()",
        "toggle: (path: OptionPath) -> ()",
        "cycle: (path: OptionPath, delta: number?) -> ()",
        "clear: (path: OptionPath) -> string?",
        "source: (path: OptionPath) -> string",
        "revert: (path: (OptionPath | OptionGroupPath)?) -> ()",
        "open: (path: OptionGroupPath?, quick: boolean?) -> ()",
    ] {
        assert!(api.contains(declaration), "{declaration}\n{api}");
    }

    // Options without a group still open at the root.
    let mut harness = open_harness(&Store::<OneOption>::default(), 24);
    let api = harness.canopy.script_api().unwrap();
    assert!(api.contains("type OptionGroupPath = never"), "{api}");
    harness.script("options.open(nil, true)").unwrap();
    assert!(panel_open(&mut harness));
}

#[test]
fn a_script_with_a_wrong_path_does_not_run() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    for call in [
        r#"options.set("listing.hiden", true)"#,
        r#"options.set("listing", true)"#,
        r#"options.open("listing.hidden")"#,
        r#"options.revert("nope")"#,
        r#"canopy.bind({ key = "x", description = "Hide", action = command.options.toggle("nope") })"#,
    ] {
        // The type check fails the whole script, so its first line never runs.
        let source = format!("options.set(\"name\", \"ran\")\n{call}");
        harness.script(&source).expect_err(call);
        assert_eq!(*store.current(), Root::default(), "{call}");
    }

    // A path that the check cannot see fails as it decodes.
    let error = harness
        .script(r#"options.toggle("listing.hiden" :: any)"#)
        .unwrap_err();
    assert!(
        error.to_string().contains("unknown option `listing.hiden`"),
        "{error}"
    );
}

#[test]
fn a_revert_takes_the_path_of_an_option_or_of_a_group() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    harness
        .script(
            r#"
            options.set("listing.hidden", true)
            options.set("listing.order", "size")
            options.set("diff.context", 5)
            options.set("diff.tab_width", 8)
            options.revert("listing.hidden")
            canopy.assert(options.source("listing.hidden") == "default")
            canopy.assert(options.source("listing.order") == "live")
            options.revert("diff")
            canopy.assert(options.source("diff.context") == "default")
            canopy.assert(options.source("diff.tab_width") == "default")
            canopy.assert(options.source("listing.order") == "live")
            "#,
        )
        .unwrap();
}

#[test]
fn the_panel_shows_values_and_changes_them() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    harness.script("options.open()").unwrap();
    let text = screen(&mut harness);
    assert!(text.contains("Options"), "{text}");
    assert!(text.contains("listing"), "{text}");
    assert!(text.contains("diff"), "{text}");

    // Into the listing group, then toggle hidden files in place.
    keys(&mut harness, &["i", "."]);
    let text = screen(&mut harness);
    assert!(text.contains("Options › listing"), "{text}");
    assert!(text.contains("hidden files"), "{text}");
    assert!(text.contains("[x]"), "{text}");
    assert!(text.contains('●'), "{text}");
    assert!(store.current().browser.listing.hidden);

    // A choice opens its variants, and a variant key chooses one.
    keys(&mut harness, &["o"]);
    let text = screen(&mut harness);
    assert!(text.contains("(•)"), "{text}");
    keys(&mut harness, &["s"]);
    assert_eq!(store.current().browser.listing.order, Order::Size);
    let text = screen(&mut harness);
    assert!(text.contains("size ▾"), "{text}");

    // A set shows no members in its row, and opens its checklist.
    let text = screen(&mut harness);
    let metadata = text.lines().find(|line| line.contains("metadata")).unwrap();
    assert!(metadata.contains("..."), "{text}");
    assert!(!metadata.contains("git"), "{text}");
    keys(&mut harness, &["m"]);
    assert!(screen(&mut harness).contains("[x]"));
    keys(&mut harness, &["g", "Esc"]);
    assert_eq!(
        store
            .current()
            .browser
            .listing
            .metadata
            .iter()
            .collect::<Vec<_>>(),
        [Column::Size]
    );

    // Back to the top, edit an integer and a text in place.
    keys(&mut harness, &["Esc", "d", "c", "Backspace", "7", "Enter"]);
    assert_eq!(store.current().diff.context, 7);
    keys(&mut harness, &["+"]);
    assert_eq!(store.current().diff.context, 8);
    keys(&mut harness, &["Esc", "a", "z", "e", "d", "Enter"]);
    assert_eq!(store.current().name, "zed");

    // x reverts the selected leaf, R reverts every leaf.
    keys(&mut harness, &["x"]);
    assert_eq!(store.current().name, "");
    keys(&mut harness, &["R"]);
    assert_eq!(*store.current(), Root::default());

    // Esc at the top closes the panel.
    keys(&mut harness, &["Esc"]);
    assert!(!panel_open(&mut harness));
    let text = screen(&mut harness);
    assert!(!text.contains("Options"), "{text}");
}

/// Return the descriptions of the bindings that act now, by key.
fn bindings(harness: &Harness) -> Vec<(String, String)> {
    harness
        .canopy
        .available_bindings(None)
        .unwrap()
        .bindings
        .into_iter()
        .filter(|binding| binding.show_in_help)
        .map(|binding| (binding.input.label(), binding.description))
        .collect()
}

/// Return whether `key` acts now with `description`.
fn bound(harness: &Harness, key: &str, description: &str) -> bool {
    let key = Key::parse_spec(key).unwrap().label();
    bindings(harness)
        .iter()
        .any(|(bound, text)| *bound == key && text == description)
}

#[test]
fn help_lists_the_keys_of_the_panel_mode() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    harness.script("options.open()").unwrap();
    assert!(bound(&harness, "S", "Choose the file to save to"));
    assert!(bound(&harness, "Esc", "Back, or close the panel"));
    assert!(bound(&harness, "q", "Close the panel"));
    // Nothing is unsaved, and the selected row is a group.
    assert!(!bound(&harness, "R", "Revert every unsaved value"));
    assert!(!bound(&harness, "x", "Revert the unsaved value"));
    assert!(!bound(&harness, "+", "Increase the number"));
    assert!(!bound(&harness, "Enter", "Commit the edit"));

    // An integer row steps, and once it changes it reverts.
    keys(&mut harness, &["d"]);
    assert!(bound(&harness, "+", "Increase the number"));
    keys(&mut harness, &["+"]);
    assert!(bound(&harness, "x", "Revert the unsaved value"));
    assert!(bound(&harness, "R", "Revert every unsaved value"));

    // An edit binds only its own keys, and its letters are text.
    keys(&mut harness, &["c"]);
    assert!(bound(&harness, "Enter", "Commit the edit"));
    assert!(bound(&harness, "Esc", "Cancel the edit"));
    assert!(!bound(&harness, "S", "Choose the file to save to"));
    assert!(!bound(&harness, "j", "Next row"));
    keys(&mut harness, &["Esc"]);

    // The save menu is a level of its own, which S does not open again.
    keys(&mut harness, &["S"]);
    assert!(bound(&harness, "Down", "Next row"));
    assert!(!bound(&harness, "S", "Choose the file to save to"));
    keys(&mut harness, &["Esc"]);
    assert!(bound(&harness, "S", "Choose the file to save to"));
}

#[test]
fn q_closes_the_panel_from_any_level_but_an_edit_types_it() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    harness.script("options.open()").unwrap();
    // The listing group, then the variants of its order: two levels down.
    keys(&mut harness, &["i", "o"]);
    assert!(screen(&mut harness).contains("(•)"));
    keys(&mut harness, &["q"]);
    assert!(!panel_open(&mut harness), "q closes the whole panel");

    // An edit takes q as text.
    harness.script("options.open()").unwrap();
    keys(&mut harness, &["a", "q", "Enter"]);
    assert_eq!(store.current().name, "q");
    assert!(panel_open(&mut harness));
    keys(&mut harness, &["q"]);
    assert!(!panel_open(&mut harness));

    // The panel opens at the top again.
    harness.script("options.open()").unwrap();
    assert!(bound(&harness, "Esc", "Back, or close the panel"));
    keys(&mut harness, &["Esc"]);
    assert!(!panel_open(&mut harness), "the panel opened at the top");
}

#[test]
fn a_selected_row_keeps_its_source_mark_off_the_selection() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    harness.script("options.open()").unwrap();
    keys(&mut harness, &["i", "."]);
    harness.render().unwrap();
    let label = harness.tbuf().style_of("hidden files").unwrap();
    let y = harness.locate("hidden files").unwrap().tl.y;
    let line = &harness.tbuf().lines()[y as usize];
    let x = line.chars().position(|ch| ch == '●').unwrap();
    let mark_at = Point::new(u32::try_from(x).unwrap(), y);
    let mark = harness.buf().get(mark_at).unwrap().style;
    // The mark keeps its colour, on the panel rather than the selection.
    assert_ne!(mark.bg, label.bg);
    assert_ne!(mark.fg, label.fg);
    // A font that draws the mark wide spills into a blank cell of the panel.
    let after = harness
        .buf()
        .get(Point::new(mark_at.x + 1, mark_at.y))
        .unwrap();
    assert_eq!(after.ch, ' ');
    assert_eq!(after.style.bg, mark.bg);
}

#[test]
fn a_group_shows_the_live_mark_of_a_value_below_it() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    harness.script("options.open()").unwrap();
    let row = |harness: &mut Harness, label: &str| {
        screen(harness)
            .lines()
            .find(|line| line.contains(label))
            .unwrap()
            .to_string()
    };
    assert!(!row(&mut harness, "listing").contains('●'));
    keys(&mut harness, &["i", ".", "Esc"]);
    assert!(row(&mut harness, "listing").contains('●'));
    assert!(!row(&mut harness, "diff").contains('●'));
    keys(&mut harness, &["R"]);
    assert!(!row(&mut harness, "listing").contains('●'));
}

/// A root of one option with help text.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
struct OneOption {
    /// Show entries whose names start with a dot.
    #[option(key = '.')]
    hidden: bool,
}

#[test]
fn the_panel_is_as_tall_as_its_rows() {
    let store: Store<OneOption> = Store::default();
    let mut harness = open_harness(&store, 24);
    harness.script("options.open()").unwrap();
    let text = screen(&mut harness);
    let lines: Vec<&str> = text.lines().collect();
    let row = lines
        .iter()
        .position(|line| line.contains("hidden"))
        .unwrap();
    assert!(lines[row - 1].contains("╭─ Options"), "{text}");
    assert!(
        lines[row + 1].contains('╰'),
        "the row ends the panel:\n{text}"
    );
    assert!(
        !text.contains("start with a dot"),
        "the panel shows no help:\n{text}"
    );
}

/// A root of more options than a short screen shows.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
struct ManyOptions {
    /// Alpha.
    alpha: bool,
    /// Bravo.
    bravo: bool,
    /// Charlie.
    charlie: bool,
    /// Delta.
    delta: bool,
    /// Echo.
    echo: bool,
    /// Foxtrot.
    foxtrot: bool,
    /// Golf.
    golf: bool,
    /// Hotel.
    hotel: bool,
    /// India.
    india: bool,
    /// Juliet.
    juliet: bool,
    /// Kilo.
    kilo: bool,
    /// Lima.
    lima: bool,
}

#[test]
fn a_short_panel_pages_by_the_rows_it_shows() {
    let labels = [
        "alpha", "bravo", "charlie", "delta", "echo", "foxtrot", "golf", "hotel", "india",
        "juliet", "kilo", "lima",
    ];
    let store: Store<ManyOptions> = Store::default();
    let mut harness = open_harness(&store, 8);
    harness.script("options.open()").unwrap();
    let first = screen(&mut harness);
    assert!(
        !first.contains("lima"),
        "the screen is shorter than the rows:\n{first}"
    );
    let mut seen = first;
    for _ in 0..labels.len() {
        keys(&mut harness, &["PageDown"]);
        seen.push_str(&screen(&mut harness));
    }
    for label in labels {
        assert!(seen.contains(label), "paging skipped {label}");
    }
}

#[test]
fn a_click_selects_a_row_and_a_second_acts_on_it() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    harness.script("options.open()").unwrap();
    harness.render().unwrap();
    harness.click_text("listing").unwrap();
    assert_eq!(panel_depth(&mut harness), 1, "the first click only selects");
    harness.click_text("listing").unwrap();
    assert_eq!(panel_depth(&mut harness), 2, "the second opens the group");

    // The level opens on its first row, so one click acts on that.
    harness.click_text("hidden files").unwrap();
    assert!(store.current().browser.listing.hidden);

    // A choice opens its variants, and closes them as one is chosen.
    harness.click_text("order").unwrap();
    harness.click_text("order").unwrap();
    assert!(screen(&mut harness).contains("(•)"));
    harness.click_text("size").unwrap();
    assert_eq!(store.current().browser.listing.order, Order::Natural);
    harness.click_text("size").unwrap();
    assert_eq!(store.current().browser.listing.order, Order::Size);
    assert_eq!(panel_depth(&mut harness), 2);

    // The level below kept its selection, and a click on the frame changes
    // nothing.
    harness.click_text("Options").unwrap();
    keys(&mut harness, &["l"]);
    assert_eq!(store.current().browser.listing.order, Order::Modified);
}

#[test]
fn a_press_ends_an_edit_as_enter_does_and_nothing_more() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    let editing = |harness: &Harness| bound(harness, "Enter", "Commit the edit");
    harness.script("options.open()").unwrap();
    keys(&mut harness, &["d", "c", "Backspace", "7"]);
    harness.click_text("tab width").unwrap();
    assert_eq!(store.current().diff.context, 7);
    assert!(!editing(&harness));
    keys(&mut harness, &["+"]);
    assert_eq!(store.current().diff.context, 8, "the row stays selected");

    // A press on the row of the edit does not begin another.
    keys(&mut harness, &["c", "Backspace", "9"]);
    harness.click_text("context").unwrap();
    assert_eq!(store.current().diff.context, 9);
    assert!(!editing(&harness));

    // Enter keeps an edit that it cannot commit, and so does a press.
    keys(&mut harness, &["c", "z"]);
    harness.click_text("tab width").unwrap();
    assert_eq!(last_notice(&harness), "\"9z\" is not an integer");
    assert!(editing(&harness));
    assert_eq!(store.current().diff.context, 9);
}

#[test]
fn a_long_panel_scrolls_with_the_wheel_and_its_thumb() {
    let store: Store<ManyOptions> = Store::default();
    let mut harness = open_harness(&store, 8);
    harness.script("options.open()").unwrap();
    assert!(screen(&mut harness).contains("alpha"));
    wheel_down(&mut harness, 5);
    let text = harness.screen();
    assert!(text.contains("lima") && !text.contains("alpha"), "{text}");

    // The wheel left the selection on the first row, so a click here selects.
    harness.click_text("lima").unwrap();
    assert!(!store.current().lima);
    harness.click_text("lima").unwrap();
    assert!(store.current().lima);

    // The thumb stands at the bottom of the frame.
    let corner = harness.locate("╮").unwrap().tl;
    let bottom = harness.locate("╯").unwrap().tl;
    point(&mut harness, mouse::Action::Down, bottom.x, bottom.y - 1);
    point(&mut harness, mouse::Action::Drag, corner.x, corner.y);
    point(&mut harness, mouse::Action::Up, corner.x, corner.y);
    let text = harness.screen();
    assert!(text.contains("alpha") && !text.contains("lima"), "{text}");

    // A key acts on the selection, and brings it back into view.
    keys(&mut harness, &["Space"]);
    assert!(!store.current().lima);
    assert!(harness.screen().contains("lima"));
}

/// The items of a list that is longer than a short screen.
const LONG_LIST: [&str; 12] = [
    "item 00", "item 01", "item 02", "item 03", "item 04", "item 05", "item 06", "item 07",
    "item 08", "item 09", "item 10", "item 11",
];

/// Open the editor list of [`LONG_LIST`] on a screen of `height` lines.
fn long_list(store: &Store<Root>, height: u32) -> Harness {
    let mut harness = open_harness(store, height);
    set_editor(&mut harness, store, &LONG_LIST);
    harness.script("options.open(\"programs\")").unwrap();
    keys(&mut harness, &["Enter"]);
    harness
}

#[test]
fn an_edit_in_a_long_list_keeps_the_keys_that_move_between_rows() {
    let store: Store<Root> = Store::default();
    let mut harness = long_list(&store, 8);
    keys(&mut harness, &["Enter"]);
    for key in ["Down", "PageDown", "End", "Up", "PageUp", "Home"] {
        keys(&mut harness, &[key]);
        assert!(harness.screen().contains("item 00█"), "{key} moved the row");
    }
    assert!(!bound(&harness, "Down", "Next row"));
    keys(&mut harness, &["j"]);
    assert!(harness.screen().contains("item 00j█"));

    // The wheel still moves the view, and the next character shows the edit.
    wheel_down(&mut harness, 5);
    assert!(!harness.screen().contains("item 00j█"));
    keys(&mut harness, &["k"]);
    assert!(harness.screen().contains("item 00jk█"));
}

#[test]
fn a_level_opens_at_its_top_and_shows_its_selection_on_return() {
    let store: Store<Root> = Store::default();
    // Three rows show, and Programs is the fourth of the top level.
    let mut harness = open_harness(&store, 7);
    set_editor(&mut harness, &store, &LONG_LIST);
    harness.script("options.open()").unwrap();
    assert!(!screen(&mut harness).contains("programs"));
    // The accelerator of a row that is out of view opens its group.
    keys(&mut harness, &["p"]);
    assert!(harness.screen().contains("editor"));
    keys(&mut harness, &["Enter"]);
    assert!(harness.screen().contains("item 00"));
    keys(&mut harness, &["End"]);
    assert!(harness.screen().contains("add an item"));
    keys(&mut harness, &["Esc"]);
    assert!(harness.screen().contains("editor"));
    keys(&mut harness, &["Esc"]);
    let text = harness.screen();
    assert!(
        text.contains("programs") && !text.contains("diff"),
        "{text}"
    );
}

#[test]
fn a_panel_that_gets_shorter_shows_its_selection() {
    let store: Store<Root> = Store::default();
    let mut harness = long_list(&store, 24);
    keys(&mut harness, &["End", "Up", "Enter"]);
    assert!(harness.screen().contains("item 11█"));
    harness
        .canopy
        .set_screen_size(Size::new(80, 8))
        .expect("the screen takes a size");
    harness.render().unwrap();
    let text = harness.screen();
    assert!(text.contains("item 11█"), "{text}");
}

#[test]
fn a_level_that_the_user_scrolled_stays_there_when_the_panel_gets_shorter() {
    let store: Store<Root> = Store::default();
    // Two of the three rows of the group show, at the height that the top
    // level had too.
    let mut harness = open_harness(&store, 6);
    harness.script("options.open()").unwrap();
    keys(&mut harness, &["i"]);
    let text = screen(&mut harness);
    assert!(text.contains("hidden files"), "{text}");
    wheel_down(&mut harness, 3);
    let text = screen(&mut harness);
    assert!(
        text.contains("metadata") && !text.contains("hidden files"),
        "{text}"
    );
    harness
        .canopy
        .set_screen_size(Size::new(80, 5))
        .expect("the screen takes a size");
    let text = screen(&mut harness);
    assert!(!text.contains("hidden files"), "{text}");
}

#[test]
fn a_list_that_changes_length_shows_its_selection() {
    let store: Store<Root> = Store::default();
    let mut harness = long_list(&store, 8);
    // A new item takes the selection, at the end of the list.
    keys(&mut harness, &["a", "z", "z", "Enter"]);
    assert_eq!(store.current().programs.editor.as_ref().unwrap().len(), 13);
    assert!(harness.screen().contains("zz"));
    keys(&mut harness, &["K"]);
    assert_eq!(store.current().programs.editor.as_ref().unwrap()[11], "zz");
    keys(&mut harness, &["J"]);

    // A write from elsewhere takes the item of the selection away.
    set_editor(&mut harness, &store, &["only"]);
    let text = screen(&mut harness);
    assert!(text.contains("only"), "{text}");
    assert!(text.contains("add an item"), "{text}");
    keys(&mut harness, &["d"]);
    assert_eq!(store.current().programs.editor.as_ref().unwrap().len(), 1);
    keys(&mut harness, &["Up", "d"]);
    assert_eq!(store.current().programs.editor, None);
}

#[test]
fn an_edit_that_fails_reports_as_a_toast_and_stays_open() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    harness.script("options.open()").unwrap();
    keys(&mut harness, &["d", "c", "Backspace"]);
    harness.type_text("abc").unwrap();
    keys(&mut harness, &["Enter"]);
    assert_eq!(last_notice(&harness), "\"abc\" is not an integer");
    assert!(
        bound(&harness, "Enter", "Commit the edit"),
        "the edit stays open"
    );
    assert_eq!(store.current().diff.context, 3);
}

#[test]
fn an_edit_takes_a_paste_as_one_line_and_a_level_takes_none() {
    // Regression: the panel read keys alone.
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    let paste = |harness: &mut Harness, text: &str| {
        let paste = Event::Paste(text.into());
        harness
            .canopy
            .turn(TurnInput::Events(vec![paste]))
            .expect("a paste");
    };
    harness.script("options.open()").unwrap();
    paste(&mut harness, "dc");
    assert!(
        !bound(&harness, "Enter", "Commit the edit"),
        "a paste runs no accelerator"
    );
    keys(&mut harness, &["d", "c", "Backspace"]);
    paste(&mut harness, "1\u{7}2\n");
    keys(&mut harness, &["Enter"]);
    assert_eq!(store.current().diff.context, 12);
    keys(&mut harness, &["Left", "a"]);
    paste(&mut harness, "one\r\ntwo");
    keys(&mut harness, &["Enter"]);
    assert_eq!(store.current().name, "one two");
}

#[test]
fn a_selects_every_member_of_a_set_or_none() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    let members = |store: &Store<Root>| {
        store
            .current()
            .browser
            .listing
            .metadata
            .iter()
            .collect::<Vec<_>>()
    };
    harness.script("options.open()").unwrap();
    keys(&mut harness, &["i"]);
    assert!(!bound(
        &harness,
        "A",
        "Select all, or none if all are selected"
    ));

    // In the checklist: every member is selected, so A selects none, and
    // then all.
    keys(&mut harness, &["m"]);
    assert!(bound(
        &harness,
        "A",
        "Select all, or none if all are selected"
    ));
    assert_eq!(members(&store), [Column::Git, Column::Size]);
    keys(&mut harness, &["A"]);
    assert_eq!(members(&store), [] as [Column; 0]);
    keys(&mut harness, &["A"]);
    assert_eq!(members(&store), [Column::Git, Column::Size]);

    // Some members select all.
    keys(&mut harness, &["g", "A"]);
    assert_eq!(members(&store), [Column::Git, Column::Size]);

    // A works on the selected set row of a group too.
    keys(&mut harness, &["Esc", "Home", "j"]);
    keys(&mut harness, &["A"]);
    assert_eq!(members(&store), [] as [Column; 0]);
}

#[test]
fn h_and_l_move_between_levels_and_step_options() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    let title = |harness: &mut Harness| {
        screen(harness)
            .lines()
            .find(|line| line.contains("╭─ Options"))
            .unwrap()
            .to_string()
    };
    harness.script("options.open()").unwrap();

    // h at the top keeps the panel open, and help does not offer it.
    assert!(!bound(&harness, "h", "Back"));
    keys(&mut harness, &["h", "Left"]);
    assert!(panel_open(&mut harness));
    assert!(bound(&harness, "Esc", "Back, or close the panel"));

    // l opens the selected group, and h goes back. The rows sort by label,
    // so Listing follows Diff.
    keys(&mut harness, &["j", "l"]);
    assert!(title(&mut harness).contains("Options › listing"));
    keys(&mut harness, &["h"]);
    assert!(!title(&mut harness).contains("listing"));
    keys(&mut harness, &["Right"]);
    assert!(title(&mut harness).contains("Options › listing"));

    // On a bool, l toggles it.
    keys(&mut harness, &["l"]);
    assert!(store.current().browser.listing.hidden);

    // On a set, l opens its checklist, and l on a member toggles it.
    keys(&mut harness, &["j", "l"]);
    assert!(title(&mut harness).contains("metadata"));
    keys(&mut harness, &["l"]);
    assert_eq!(
        store
            .current()
            .browser
            .listing
            .metadata
            .iter()
            .collect::<Vec<_>>(),
        [Column::Size]
    );
    keys(&mut harness, &["h"]);

    // On a choice, l steps to the next variant in place.
    keys(&mut harness, &["j", "l"]);
    assert_eq!(store.current().browser.listing.order, Order::Size);
    assert!(!title(&mut harness).contains("order"));
    keys(&mut harness, &["h", "h"]);
    assert!(panel_open(&mut harness));
}

/// A root whose accelerators take keys that the panel binds too.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
struct Shadowing {
    /// An option on the revert key.
    #[option(key = 'x')]
    extra: bool,
    /// A number.
    #[option(key = 'n', min = 0, max = 9, default = 1)]
    count: u32,
}

#[test]
fn an_accelerator_takes_a_panel_key_in_its_level() {
    let store: Store<Shadowing> = Store::default();
    let mut harness = open_harness(&store, 24);
    harness.script("options.open()").unwrap();
    // Count sorts before Extra.
    keys(&mut harness, &["+"]);
    assert_eq!(store.current().count, 2);

    // x is the accelerator of the level, so it toggles its option, and the
    // count keeps its live value. Help does not offer x as a revert.
    assert!(!bound(&harness, "x", "Revert the unsaved value"));
    keys(&mut harness, &["x"]);
    assert!(store.current().extra);
    assert_eq!(store.current().count, 2);

    // R always reverts.
    keys(&mut harness, &["R"]);
    assert_eq!(*store.current(), Shadowing::default());
}

/// Open the panel of `store` after `canopy.rebind(from, to)` moved a key of the
/// panel.
fn rebound_panel(store: &Store<Shadowing>, from: &str, to: &str) -> Harness {
    let mut harness = open_harness(store, 24);
    harness
        .script(&format!(
            r#"canopy.rebind("{from}", {to}, {{ group = "options.panel" }}); options.open()"#
        ))
        .unwrap();
    harness
}

#[test]
fn regression_a_moved_panel_key_acts_beside_the_accelerator_on_its_old_key() {
    // The panel key moves off the accelerator, or gets a second key.
    for to in [r#""F8""#, r#"{ "x", "F8" }"#] {
        let store: Store<Shadowing> = Store::default();
        let mut harness = rebound_panel(&store, "x", to);
        keys(&mut harness, &["+"]);
        assert_eq!(store.current().count, 2, "{to}");
        assert!(bound(&harness, "F8", "Revert the unsaved value"), "{to}");
        keys(&mut harness, &["F8"]);
        assert_eq!(store.current().count, 1, "{to}");

        // x still toggles its option, on the selected row or not.
        assert!(!bound(&harness, "x", "Revert the unsaved value"), "{to}");
        keys(&mut harness, &["+", "x"]);
        assert!(store.current().extra, "{to}");
        assert_eq!(store.current().count, 2, "{to}");
    }
}

#[test]
fn regression_an_accelerator_takes_a_panel_key_that_moves_onto_it() {
    // n is the accelerator of the count, so it opens the edit of the count,
    // from any row, and neither steps the count nor moves the selection.
    for (from, description) in [("+", "Increase the number"), ("Up", "Previous row")] {
        let store: Store<Shadowing> = Store::default();
        let mut harness = rebound_panel(&store, from, r#""n""#);
        keys(&mut harness, &["Down"]);
        assert!(!bound(&harness, "n", description), "{from}");
        keys(&mut harness, &["n"]);
        assert!(bound(&harness, "Enter", "Commit the edit"), "{from}");
        harness.type_text("2").unwrap();
        keys(&mut harness, &["Backspace", "Enter"]);
        assert_eq!(*store.current(), Shadowing::default(), "{from}");
    }
}

#[test]
fn regression_an_edit_takes_a_character_that_an_edit_key_moves_onto() {
    let store: Store<Shadowing> = Store::default();
    let mut harness = open_harness(&store, 24);
    harness
        .script(
            r#"
            canopy.rebind("Backspace", { "Backspace", "7" }, { group = "options.edit" })
            options.open()
            "#,
        )
        .unwrap();
    keys(&mut harness, &["n", "Backspace", "7", "Enter"]);
    assert_eq!(store.current().count, 7);
}

#[test]
fn quick_mode_closes_after_one_change() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    harness.script("options.open(nil, true)").unwrap();
    let text = screen(&mut harness);
    assert!(text.contains("Options (quick)"), "{text}");
    keys(&mut harness, &["i", "o"]);
    assert!(panel_open(&mut harness));
    keys(&mut harness, &["s"]);
    assert!(!panel_open(&mut harness));
    assert_eq!(store.current().browser.listing.order, Order::Size);

    harness.script("options.open(\"listing\", true)").unwrap();
    keys(&mut harness, &["."]);
    assert!(!panel_open(&mut harness));
    assert!(store.current().browser.listing.hidden);
}

#[test]
fn the_panel_edits_lists_and_saves() {
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global").join("options.toml");
    let store: Store<Root> = Store::load(&OptionFiles {
        global: Some(global.clone()),
        ..OptionFiles::default()
    });
    let mut harness = options_harness(&store);
    harness.script("options.open()").unwrap();
    keys(&mut harness, &["p", "Enter", "a"]);
    harness.type_text("vim").unwrap();
    keys(&mut harness, &["Enter", "a"]);
    harness.type_text("-f").unwrap();
    keys(&mut harness, &["Enter"]);
    assert_eq!(
        store.current().programs.editor,
        Some(vec!["vim".to_string(), "-f".to_string()])
    );
    keys(&mut harness, &["K"]);
    assert_eq!(
        store.current().programs.editor,
        Some(vec!["-f".to_string(), "vim".to_string()])
    );
    keys(&mut harness, &["d"]);
    assert_eq!(
        store.current().programs.editor,
        Some(vec!["vim".to_string()])
    );
    keys(&mut harness, &["Esc", "Esc", "S"]);
    let text = screen(&mut harness);
    assert!(text.contains("Options › save"), "{text}");
    let global_row = text.lines().find(|line| line.contains("global")).unwrap();
    assert!(global_row.contains("options.toml"), "{text}");
    keys(&mut harness, &["g"]);
    assert!(
        !screen(&mut harness).contains("Options › save"),
        "a save leaves the level"
    );
    let text = fs::read_to_string(&global).unwrap();
    assert!(text.contains("editor = [\"vim\"]"), "{text}");
    let saved = last_notice(&harness);
    assert!(saved.starts_with("Saved to "), "{saved}");
    let text = screen(&mut harness);
    assert!(
        !text.contains("Saved to"),
        "the panel shows no message: {text}"
    );

    // A revert and a clear report as toasts too.
    keys(&mut harness, &["i", ".", "Esc", "R"]);
    assert_eq!(last_notice(&harness), "Reverted unsaved options");
    keys(&mut harness, &["p", "X"]);
    let cleared = last_notice(&harness);
    assert!(
        cleared.starts_with("Cleared programs.editor from "),
        "{cleared}"
    );
    // No file sets the option now, so X has nothing to clear, and help
    // leaves it out.
    assert!(!bound(&harness, "X", "Clear the option from its file"));
}

/// Set the editor list of `store` to `items` through the harness.
fn set_editor(harness: &mut Harness, store: &Store<Root>, items: &[&str]) {
    let handle = store.handle();
    let items: Vec<String> = items.iter().map(|item| (*item).to_string()).collect();
    harness
        .with_root_widget_context(|_: &mut Options<Root>, context| {
            handle.update(context, move |root| root.programs.editor = Some(items))
        })
        .unwrap();
}

/// Open an editor list of `start`, start an edit of the item at `index`,
/// write `during` while the edit is open, then finish the edit with
/// `finish`. Return the list, whether the edit is still open, and the last
/// notice.
fn edit_editor_item(
    start: &[&str],
    index: usize,
    during: &[&str],
    finish: &[&str],
) -> (Vec<String>, bool, String) {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    set_editor(&mut harness, &store, start);
    harness.script("options.open()").unwrap();
    keys(&mut harness, &["p", "Enter"]);
    for _ in 0..index {
        keys(&mut harness, &["j"]);
    }
    keys(&mut harness, &["Enter"]);
    set_editor(&mut harness, &store, during);
    keys(&mut harness, finish);
    let editing = bound(&harness, "Enter", "Commit the edit");
    let items = store.current().programs.editor.clone().unwrap_or_default();
    (items, editing, last_notice(&harness))
}

#[test]
fn regression_a_list_edit_follows_its_item_when_a_write_moves_it() {
    let (items, editing, _) =
        edit_editor_item(&["a", "b", "c"], 1, &["b", "a", "c"], &["X", "Enter"]);
    assert_eq!(items, ["bX", "a", "c"]);
    assert!(!editing);
    // A deletion follows the item too.
    let (items, _, _) =
        edit_editor_item(&["a", "b", "c"], 1, &["b", "a", "c"], &["ctrl+u", "Enter"]);
    assert_eq!(items, ["a", "c"]);
}

#[test]
fn regression_a_list_edit_of_a_removed_item_changes_nothing() {
    let (items, editing, notice) =
        edit_editor_item(&["a", "b", "c"], 1, &["a", "c"], &["X", "Enter"]);
    assert_eq!(items, ["a", "c"]);
    assert!(editing, "the edit stays open with its text");
    assert!(
        notice.contains("changed while it was being edited"),
        "{notice}"
    );
}

#[test]
fn regression_a_list_edit_with_two_duplicates_changes_nothing() {
    for finish in [&["X", "Enter"][..], &["ctrl+u", "Enter"][..]] {
        let (items, _, notice) = edit_editor_item(&["a", "b", "c"], 1, &["b", "x", "b"], finish);
        assert_eq!(items, ["b", "x", "b"], "{finish:?}");
        assert!(
            notice.contains("changed while it was being edited"),
            "{notice}"
        );
    }
}

#[test]
fn an_unchanged_item_at_its_index_wins_over_a_duplicate() {
    let (items, _, _) = edit_editor_item(&["a", "b", "c"], 1, &["b", "b", "c"], &["X", "Enter"]);
    assert_eq!(items, ["b", "bX", "c"]);
    let (items, _, _) =
        edit_editor_item(&["a", "b", "c"], 1, &["b", "b", "c"], &["ctrl+u", "Enter"]);
    assert_eq!(items, ["b", "c"]);
}

#[test]
fn the_save_level_keys_are_no_reserved_keys() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    harness.script("options.open()").unwrap();
    keys(&mut harness, &["S"]);
    let text = screen(&mut harness);
    let row = |label: &str| {
        text.lines()
            .find(|line| line.contains(label))
            .unwrap_or_default()
            .trim_start_matches(['│', ' '])
            .chars()
            .next()
    };
    assert_eq!(row("global"), Some('g'), "{text}");
    assert_eq!(row("local"), Some('o'), "l is the forward key: {text}");
    // So l and Right act on the selected row, as in every other level.
    assert!(bound(
        &harness,
        "l",
        "Open the selected row, or step its option"
    ));
    assert!(bound(
        &harness,
        "Right",
        "Open the selected row, or step its option"
    ));
}

/// Return the message of the newest notice.
fn last_notice(harness: &Harness) -> String {
    harness
        .canopy
        .notices()
        .last()
        .map_or_default(|notice| notice.message.clone())
}

/// A root that shows its listing options inline.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
struct InlineRoot {
    /// Listing options, shown at the top.
    #[option(inline)]
    listing: Listing,
    /// Diff options.
    #[option(key = 'd')]
    diff: Diff,
}

#[test]
fn inline_groups_show_in_their_parent() {
    let schema = crate::Schema::of::<InlineRoot>();
    assert!(schema.leaf("listing.hidden").is_some());
    let shown: Vec<String> = model::panel_items(&schema.root, "")
        .into_iter()
        .map(|(holder, item)| crate::join_path(&holder, item.name()))
        .collect();
    assert_eq!(
        shown,
        // By label: diff, hidden files, metadata, order.
        [
            "diff",
            "listing.hidden",
            "listing.metadata",
            "listing.order"
        ]
    );
    let store: Store<InlineRoot> = Store::default();
    let mut harness = open_harness(&store, 24);
    harness.script("options.open(nil, true)").unwrap();
    let text = screen(&mut harness);
    assert!(text.contains("hidden files"), "{text}");
    keys(&mut harness, &["."]);
    assert!(store.current().listing.hidden);
    assert!(!panel_open(&mut harness));
}

/// The paths and the context value of each notification.
type Heard = Vec<(Vec<String>, u32)>;

#[test]
fn a_write_can_read_the_store_and_a_callback_can_revert() {
    let store: Store<Root> = Store::default();
    let root = store.handle();
    let reader = root.clone();
    let backend = store.backend();
    let heard: Rc<RefCell<Heard>> = Rc::default();
    let log = Rc::clone(&heard);
    root.subscribe("diff", move |context, root, changes: &Changes| {
        log.borrow_mut()
            .push((changes.paths().to_vec(), root.diff.context));
        // A revert during a notification waits for the round to end.
        if root.diff.context == 9 {
            backend.revert(context, Some("diff"))?;
        }
        Ok(())
    });
    with_context(|context| {
        // The write reads the store while it runs.
        root.update(context, move |root| {
            root.diff.context = reader.get().diff.tab_width + 5;
        })?;
        Ok(())
    });
    assert_eq!(root.get().diff.context, 3, "the revert ran after the round");
    assert_eq!(
        *heard.borrow(),
        vec![
            (vec!["diff.context".to_string()], 9),
            (vec!["diff.context".to_string()], 3)
        ]
    );
}

/// Run `f` in the context of a fresh harness, and return the harness to
/// read its notices.
fn in_harness(f: impl FnOnce(&mut dyn Context) -> Result<()>) -> Harness {
    let mut harness = Harness::new(Blank).expect("the harness builds");
    harness
        .with_root_widget_context(|_: &mut Blank, context| f(context))
        .expect("the closure succeeds");
    harness
}

/// Return the messages of the harness's notices.
fn notices(harness: &Harness) -> Vec<String> {
    harness
        .canopy
        .notices()
        .iter()
        .map(|notice| notice.message.clone())
        .collect()
}

#[test]
fn regression_a_subscriber_update_then_revert_ends_reverted() {
    let store: Store<Root> = Store::default();
    let root = store.handle();
    let writer = root.clone();
    let backend = store.backend();
    root.subscribe("diff.tab_width", move |context, root, _| {
        if root.diff.tab_width == 8 {
            writer.update(context, |root| root.diff.context = 1)?;
            backend.revert(context, Some("diff.context"))?;
        }
        Ok(())
    });
    with_context(|context| root.update(context, |root| root.diff.tab_width = 8));
    assert_eq!(root.get().diff.tab_width, 8);
    assert_eq!(root.get().diff.context, 3, "the revert follows the update");
}

#[test]
fn regression_a_save_in_a_round_writes_the_queued_writes() {
    let directory = tempfile::tempdir().unwrap();
    let global = options_file(directory.path(), "");
    let store: Store<Root> = Store::load(&OptionFiles {
        global: Some(global.clone()),
        ..OptionFiles::default()
    });
    let root = store.handle();
    let writer = root.clone();
    let backend = store.backend();
    let saved = Rc::new(RefCell::new(None));
    let result = Rc::clone(&saved);
    root.subscribe("diff.tab_width", move |context, root, _| {
        if root.diff.tab_width == 8 {
            writer.update(context, |root| root.diff.context = 1)?;
            *result.borrow_mut() = Some(backend.save(context, Scope::Global)?);
        }
        Ok(())
    });
    let harness = in_harness(|context| root.update(context, |root| root.diff.tab_width = 8));
    let text = fs::read_to_string(&global).unwrap();
    assert!(text.contains("tab_width = 8"), "{text}");
    assert!(text.contains("context = 1"), "{text}");
    assert_eq!(
        store.backend().source("diff.context"),
        Source::File {
            path: global,
            scope: Scope::Global,
        }
    );
    assert_eq!(*saved.borrow(), Some(Ok(Saved::Deferred)));
    let notices = notices(&harness);
    assert!(
        notices.iter().any(|notice| notice.starts_with("Saved to")),
        "{notices:?}"
    );
}

#[test]
fn regression_a_save_without_an_edit_says_so() {
    let directory = tempfile::tempdir().unwrap();
    let global = directory.path().join("options.toml");
    let store: Store<Root> = Store::load(&OptionFiles {
        global: Some(global.clone()),
        ..OptionFiles::default()
    });
    let mut harness = options_harness(&store);
    harness
        .script(r#"canopy.assert(options.save("global") == nil, "nothing was saved")"#)
        .unwrap();
    harness.script("options.open()").unwrap();
    keys(&mut harness, &["S", "g"]);
    assert_eq!(last_notice(&harness), "Nothing to save");

    // A save that waits for a round tells the same when it runs.
    let root = store.handle();
    let backend = store.backend();
    root.subscribe("diff", move |context, root, _| {
        if root.diff.context == 1 {
            backend.revert(context, None)?;
            backend.save(context, Scope::Global)?.unwrap();
        }
        Ok(())
    });
    let harness = in_harness(|context| root.update(context, |root| root.diff.context = 1));
    assert_eq!(notices(&harness), ["Nothing to save"]);
    assert!(!global.exists());
}

/// A save that leaves its file as it is saves nothing, and writes no file.
#[test]
fn regression_a_save_that_changes_no_file_says_so() {
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("global").join("options.toml");
    let text = "[diff]\ncontext = 5\n[listing]\norder = 'size'\n";
    let local = options_file(&root.path().join("local"), text);
    let store: Store<Root> = Store::load(&OptionFiles {
        global: Some(global.clone()),
        locals: vec![local.clone()],
        local_target: Some(local.clone()),
    });
    let mut harness = options_harness(&store);
    // The live value is the default, and only the local file sets another.
    harness.script(r#"options.set("diff.context", 3)"#).unwrap();
    harness.script("options.open()").unwrap();
    keys(&mut harness, &["S", "g"]);
    assert_eq!(last_notice(&harness), "Nothing to save");
    assert!(!global.exists(), "it creates no file");
    let backend = store.backend();
    assert_eq!(backend.source("diff.context"), Source::Live);

    with_context(|context| {
        // The global file takes one value, and then holds it already.
        backend
            .set(context, "listing.hidden", Value::Bool(true))?
            .unwrap();
        let saved = backend.save(context, Scope::Global)?.unwrap();
        assert_eq!(saved, Saved::Written(global.clone()));
        assert_eq!(
            fs::read_to_string(&global).unwrap(),
            "[listing]\nhidden = true\n"
        );
        let saved = backend.save(context, Scope::Global)?.unwrap();
        assert_eq!(saved, Saved::Nothing);
        assert_eq!(backend.source("diff.context"), Source::Live);

        // Another program wrote the value to the file, in its own style.
        fs::write(&global, "[listing]\norder = 'modified'\n").unwrap();
        backend
            .set(context, "listing.order", Value::Choice("modified".into()))?
            .unwrap();
        let saved = backend.save(context, Scope::Global)?.unwrap();
        assert_eq!(saved, Saved::Nothing);
        assert_eq!(
            fs::read_to_string(&global).unwrap(),
            "[listing]\norder = 'modified'\n"
        );
        Ok(())
    });
    assert_eq!(fs::read_to_string(&local).unwrap(), text);
}

#[test]
fn a_save_that_fails_in_a_round_posts_its_error() {
    let store: Store<Root> = Store::default();
    let root = store.handle();
    let backend = store.backend();
    root.subscribe("diff", move |context, _, _| {
        backend.save(context, Scope::Local)?.ok();
        Ok(())
    });
    let harness = in_harness(|context| root.update(context, |root| root.diff.context = 1));
    let notices = notices(&harness);
    assert!(
        notices
            .iter()
            .any(|notice| notice.contains("no local directory")),
        "{notices:?}"
    );
}

#[test]
fn a_deferred_clear_follows_a_queued_save() {
    let directory = tempfile::tempdir().unwrap();
    let global = options_file(directory.path(), "");
    let store: Store<Root> = Store::load(&OptionFiles {
        global: Some(global.clone()),
        ..OptionFiles::default()
    });
    let root = store.handle();
    let backend = store.backend();
    let cleared = Rc::new(RefCell::new(None));
    let result = Rc::clone(&cleared);
    root.subscribe("diff.context", move |context, root, _| {
        if root.diff.context == 1 {
            backend.save(context, Scope::Global)?.unwrap();
            *result.borrow_mut() = Some(backend.clear(context, "diff.context")?);
        }
        Ok(())
    });
    let harness = in_harness(|context| root.update(context, |root| root.diff.context = 1));
    assert_eq!(*cleared.borrow(), Some(Ok(Cleared::Deferred)));
    // The save wrote the value, and the clear then removed it.
    let text = fs::read_to_string(&global).unwrap();
    assert!(!text.contains("context"), "{text}");
    assert_eq!(root.get().diff.context, 3);
    let notices = notices(&harness);
    assert!(
        notices
            .iter()
            .any(|notice| notice.starts_with("Cleared diff.context from")),
        "{notices:?}"
    );
}

#[test]
fn the_save_and_clear_commands_in_a_round_defer_and_post_their_notices() {
    let directory = tempfile::tempdir().unwrap();
    let global = options_file(directory.path(), "[diff]\ncontext = 2\n");
    let store: Store<Root> = Store::load(&OptionFiles {
        global: Some(global.clone()),
        ..OptionFiles::default()
    });
    let mut harness = options_harness(&store);
    let root = store.handle();
    let returned: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
    let seen = Rc::clone(&returned);
    root.subscribe("diff.tab_width", move |context, root, _| {
        if root.diff.tab_width == 8 {
            let host = context.root_id();
            let results =
                context.with_widget_mut(host, |options: &mut Options<Root>, context| {
                    let saved = options.save(context, Scope::Global)?;
                    let cleared = options.clear(context, leaf("diff.context"))?;
                    Ok([saved, cleared])
                })?;
            seen.borrow_mut().extend(results);
        }
        Ok(())
    });
    harness
        .canopy
        .with_root_context(|context| root.update(context, |root| root.diff.tab_width = 8))
        .unwrap();
    assert_eq!(
        *returned.borrow(),
        [Some("deferred".to_string()), Some("deferred".to_string())]
    );
    let text = fs::read_to_string(&global).unwrap();
    assert!(text.contains("tab_width = 8"), "{text}");
    assert!(!text.contains("context"), "{text}");
    let notices = notices(&harness);
    let shown = display_path(&global);
    assert_eq!(
        notices,
        [
            format!("Saved to {shown}"),
            format!("Cleared diff.context from {shown}"),
        ]
    );
}

#[test]
fn regression_a_set_in_a_round_names_the_value_that_it_writes() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    let root = store.handle();
    root.subscribe("diff.tab_width", |context, root, _| {
        if root.diff.tab_width != 8 {
            return Ok(());
        }
        let host = context.root_id();
        context.with_widget_mut(host, |options: &mut Options<Root>, context| {
            options.set(context, leaf("diff.context"), ArgValue::Int(9))
        })
    });
    harness
        .canopy
        .with_root_context(|context| root.update(context, |root| root.diff.tab_width = 8))
        .unwrap();
    assert_eq!(store.current().diff.context, 9);
    assert_eq!(notices(&harness), ["context: 9"]);
}

#[test]
fn regression_steps_in_a_round_follow_each_other() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    let root = store.handle();
    root.subscribe("diff.tab_width", |context, root, _| {
        if root.diff.tab_width != 8 {
            return Ok(());
        }
        let host = context.root_id();
        context.with_widget_mut(host, |options: &mut Options<Root>, context| {
            for _ in 0..2 {
                options.toggle(context, leaf("listing.hidden"))?;
                options.cycle(context, leaf("diff.context"), None)?;
            }
            Ok(())
        })
    });
    harness
        .canopy
        .with_root_context(|context| root.update(context, |root| root.diff.tab_width = 8))
        .unwrap();
    let current = store.current();
    assert!(!current.browser.listing.hidden, "two toggles cancel out");
    assert_eq!(current.diff.context, 5, "two steps from 3");
    assert_eq!(
        notices(&harness),
        [
            "hidden files: on",
            "context: 4",
            "hidden files: off",
            "context: 5"
        ]
    );
}

#[test]
fn regression_two_subscribers_in_one_round_see_the_same_store() {
    let store: Store<Root> = Store::default();
    let root = store.handle();
    let backend = store.backend();
    let seen: Rc<RefCell<Vec<u32>>> = Rc::default();
    let first = Rc::clone(&seen);
    let reader = root.clone();
    root.subscribe("diff", move |context, root, _| {
        first.borrow_mut().push(root.diff.context);
        if root.diff.context == 1 {
            backend.revert(context, None)?;
        }
        Ok(())
    });
    let second = Rc::clone(&seen);
    root.subscribe("diff", move |_, _, _| {
        second.borrow_mut().push(reader.get().diff.context);
        Ok(())
    });
    with_context(|context| root.update(context, |root| root.diff.context = 1));
    assert_eq!(*seen.borrow(), [1, 1, 3, 3]);
}

#[test]
fn saves_write_only_what_changed() {
    let root = tempfile::tempdir().unwrap();
    let global = options_file(&root.path().join("global"), "[diff]\ntab_width = 8\n");
    let local = root.path().join("local").join("options.toml");
    let store: Store<Root> = Store::load(&OptionFiles {
        global: Some(global.clone()),
        locals: Vec::new(),
        local_target: Some(local.clone()),
    });
    let backend = store.backend();
    assert_eq!(backend.get("diff.tab_width"), Some(Value::Int(8)));
    with_context(|context| {
        // Nothing live, nothing written.
        let saved = backend.save(context, Scope::Local)?.unwrap();
        assert_eq!(saved, Saved::Nothing);
        assert!(!local.exists(), "an empty save creates no file");

        backend
            .set(context, "diff.tab_width", Value::Int(2))?
            .unwrap();
        backend.save(context, Scope::Global)?.unwrap();
        let text = fs::read_to_string(&global).unwrap();
        assert!(text.contains("tab_width = 2"), "{text}");
        Ok(())
    });

    // A global save of an unset optional removes the global file's value,
    // since nothing below the global file sets it.
    let programs = options_file(
        &root.path().join("programs"),
        "[programs]\neditor = [\"vi\"]\n",
    );
    let store: Store<Root> = Store::load(&OptionFiles {
        global: Some(programs.clone()),
        locals: Vec::new(),
        local_target: Some(local),
    });
    let backend = store.backend();
    assert_eq!(backend.take_warnings(), Vec::<String>::new());
    assert_eq!(
        backend.get("programs.editor"),
        Some(Value::List(vec!["vi".into()]))
    );
    with_context(|context| {
        backend
            .set(context, "programs.editor", Value::Unset)?
            .unwrap();
        backend.save(context, Scope::Global)?.unwrap();
        assert_eq!(backend.source("programs.editor"), Source::Default);
        assert!(!fs::read_to_string(&programs).unwrap().contains("editor"));
        Ok(())
    });
}

#[test]
fn opening_an_open_panel_moves_it_to_the_group() {
    let store: Store<Root> = Store::default();
    let mut harness = options_harness(&store);
    harness.script("options.open()").unwrap();
    harness.script("options.open(\"diff\")").unwrap();
    assert!(panel_open(&mut harness));
    let text = screen(&mut harness);
    assert!(text.contains("Options › diff"), "{text}");
    keys(&mut harness, &["Esc"]);
    assert!(!panel_open(&mut harness));
}

/// Options with an order of the metadata columns.
#[derive(OptionGroup, Clone, Debug, PartialEq)]
struct Ranked {
    /// The columns, most wanted first.
    #[option(key = 'r')]
    rank: crate::Order<Column>,
    /// The columns to show.
    #[option(key = 'm')]
    shown: Set<Column>,
}

#[test]
fn an_order_holds_every_variant_once() {
    use crate::{LeafValue, Order as Ranking};

    let order: Ranking<Column> = [Column::Size, Column::Size].into_iter().collect();
    assert_eq!(
        order.iter().collect::<Vec<_>>(),
        [Column::Size, Column::Git]
    );
    assert_eq!(
        Ranking::<Column>::default().iter().collect::<Vec<_>>(),
        [Column::Git, Column::Size],
        "the default is the declared order"
    );
    let read = Ranking::<Column>::from_value(&Value::List(vec!["size".into()])).unwrap();
    assert_eq!(
        read.to_value(),
        Value::List(vec!["size".into(), "git".into()]),
        "a partial list gets the missing variants appended"
    );
    assert!(Ranking::<Column>::from_value(&Value::List(vec!["bogus".into()])).is_err());
    assert_eq!(
        read.with_first(Column::Git).iter().collect::<Vec<_>>(),
        [Column::Git, Column::Size]
    );
}

#[test]
fn a_file_set_or_order_keeps_the_names_it_knows() {
    let root = tempfile::tempdir().unwrap();
    let global = options_file(
        &root.path().join("global"),
        // A known name matches in any case, as a choice does.
        "rank = [\"bogus\", \"Size\"]\nshown = [\"bogus\", \"git\"]\n",
    );
    let store: Store<Ranked> = Store::load(&OptionFiles {
        global: Some(global),
        ..OptionFiles::default()
    });
    let warnings = store.backend().take_warnings();
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(
        warnings[0].contains("rank: unknown member bogus"),
        "{warnings:?}"
    );
    assert!(
        warnings[1].contains("shown: unknown member bogus"),
        "{warnings:?}"
    );
    assert_eq!(
        store.current().rank.iter().collect::<Vec<_>>(),
        [Column::Size, Column::Git]
    );
    assert_eq!(
        store.current().shown.iter().collect::<Vec<_>>(),
        [Column::Git]
    );
}

#[test]
fn regression_quick_mode_keeps_a_changed_set_open_under_the_save_level() {
    let store: Store<Ranked> = Store::default();
    let mut harness = open_harness(&store, 24);
    harness.script("options.open(nil, true)").unwrap();
    keys(&mut harness, &["m", "g"]);
    assert!(!store.current().shown.is_full());
    // The save level opens over the changed set, and leaving it returns to
    // the set.
    keys(&mut harness, &["S"]);
    assert!(screen(&mut harness).contains("save"));
    keys(&mut harness, &["Esc"]);
    assert!(
        panel_open(&mut harness),
        "Esc on the save level closed the panel"
    );
    let text = screen(&mut harness);
    assert!(!text.contains("save"), "{text}");
    // Leaving the changed set ends the quick change.
    keys(&mut harness, &["Esc"]);
    assert!(!panel_open(&mut harness));
}

/// Return the depth of the open panel's level, from the title on the
/// screen.
fn panel_depth(harness: &mut Harness) -> usize {
    let text = screen(harness);
    let title = text
        .lines()
        .find(|line| line.contains("Options"))
        .expect("the open panel shows its title");
    title.matches(" › ").count() + 1
}

/// Quick mode closes the panel only on a change, at the top level, or as the
/// user leaves a level on which a value changed.
#[test]
fn quick_mode_closes_only_after_a_change_on_a_level_left() {
    let store: Store<Ranked> = Store::default();
    let changes = Rc::new(Cell::new(0_usize));
    let counted = Rc::clone(&changes);
    store.handle().subscribe("", move |_, _, _| {
        counted.set(counted.get() + 1);
        Ok(())
    });
    // One harness serves every case, which starts from the defaults.
    let harness = RefCell::new(open_harness(&store, 24));
    let presses = vec(select(vec!["r", "m", "g", "J", "S", "Esc"]), 1..12);
    // A fixed seed makes each run, and so each failure, the same.
    let mut runner = TestRunner::new_with_rng(
        ProptestConfig::with_cases(256),
        TestRng::deterministic_rng(RngAlgorithm::ChaCha),
    );
    let result = runner.run(&presses, |presses| {
        let mut harness = harness.borrow_mut();
        harness
            .script("options.close(); options.revert(); options.open(nil, true)")
            .unwrap();
        // Whether a value changed on each open level, from the top.
        let mut model = vec![false];
        for press in presses {
            let before = changes.get();
            let depth = model.len();
            keys(&mut harness, &[press]);
            let changed = changes.get() != before;
            if !panel_open(&mut harness) {
                let left_changed = press == "Esc" && (depth == 1 || model[depth - 1]);
                prop_assert!(
                    changed || left_changed,
                    "{press} closed the panel at depth {depth} without a change: {model:?}",
                );
                harness.script("options.open(nil, true)").unwrap();
                model = vec![false];
                continue;
            }
            prop_assert!(
                !(press == "Esc" && depth > 1 && model[depth - 1]),
                "Esc left a changed level and kept the panel: {model:?}",
            );
            let now = panel_depth(&mut harness);
            model.resize(now, false);
            if changed {
                // A change that keeps the panel open is on a level of many
                // steps.
                model[now - 1] = true;
            }
        }
        Ok(())
    });
    if let Err(error) = result {
        panic!("{error}");
    }
}

#[test]
fn the_panel_moves_an_order_and_quick_mode_waits_for_its_level() {
    let store: Store<Ranked> = Store::default();
    let mut harness = open_harness(&store, 24);
    harness.script("options.open(nil, true)").unwrap();
    let text = screen(&mut harness);
    assert!(
        text.contains("git › size"),
        "the row shows the order: {text}"
    );

    // A move is a change, and the level stays open for the next one.
    keys(&mut harness, &["r", "J"]);
    assert_eq!(
        store.current().rank.iter().collect::<Vec<_>>(),
        [Column::Size, Column::Git]
    );
    assert!(panel_open(&mut harness), "the order level stays open");
    keys(&mut harness, &["K", "J"]);
    assert_eq!(
        store.current().rank.iter().collect::<Vec<_>>(),
        [Column::Size, Column::Git]
    );
    // Leaving the changed level ends the quick change.
    keys(&mut harness, &["Esc"]);
    assert!(!panel_open(&mut harness));

    // A set's checklist waits in the same way.
    harness.script("options.open(nil, true)").unwrap();
    keys(&mut harness, &["m", "g"]);
    assert!(panel_open(&mut harness), "the checklist stays open");
    keys(&mut harness, &["z"]);
    assert!(store.current().shown.is_full());
    keys(&mut harness, &["Esc"]);
    assert!(!panel_open(&mut harness));

    // Leaving a level that changed nothing keeps the panel.
    harness.script("options.open(nil, true)").unwrap();
    keys(&mut harness, &["r", "Esc"]);
    assert!(panel_open(&mut harness));
}
