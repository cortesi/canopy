# Getting Started

This page builds a Canopy application outside the Canopy workspace. It starts
with an empty directory and ends with a rendered application that an agent can
drive. Every code block comes from [`examples/hello`](../examples/hello), which
is compiled and tested in this repository. Copy that directory and rename the
package to skip the typing.

The example is one widget with one command. Replace the widget and keep
everything else.

## 1. Layout

Use a virtual workspace with the application in `crates/<app>`:

```text
hello/
├── .canopyctl.toml
├── Cargo.toml
├── smoke/bootstrap.luau
└── crates/hello/
    ├── Cargo.toml
    ├── src/default_config.luau
    ├── src/lib.rs
    ├── src/main.rs
    └── tests/smoke.rs
```

`.canopyctl.toml` and the `smoke/` suite sit at the workspace root, because
`canopyctl` resolves both against the directory that holds the config file.
`examples/hello` keeps them beside its own manifest instead, because it is a
member of the Canopy workspace rather than a workspace of its own.

The workspace manifest carries the settings every member shares:

```toml
[workspace]
members = ["crates/hello"]
resolver = "3"

[workspace.package]
edition = "2024"
license = "MIT"
```

Canopy is not published yet, so depend on a sibling checkout by path and leave
the versions off:

```toml
[dependencies]
anyhow = "1.0"
canopy = { path = "../../../canopy/crates/canopy" }
canopy-mcp = { path = "../../../canopy/crates/canopy-mcp", features = ["clap"] }
canopy-widgets = { path = "../../../canopy/crates/canopy-widgets", default-features = false }
clap = { version = "4.5", features = ["derive"] }

[dev-dependencies]
canopy = { path = "../../../canopy/crates/canopy", features = ["testing"] }
tempfile = "3.23"
```

Declare the `testing` feature only in `[dev-dependencies]`. It carries the test
harness, and a production dependency on it compiles test-only code into the
shipped binary.

Cargo needs a lockfile before some tools run. Create one with
`cargo generate-lockfile`.

## 2. Build

A widget is a struct that implements `Widget`. Mark the command surface with
`derive_commands` and `#[command]`:

```rust
/// A greeting and a counter driven by one command.
pub struct Hello {
    /// Current counter value, rendered under the greeting.
    count: i32,
}

#[derive_commands]
impl Hello {
    /// Create the widget with a zeroed counter.
    fn new() -> Self {
        Self { count: 0 }
    }

    /// Add a signed amount to the counter.
    /// @param delta Negative values count down; positive values count up.
    #[command]
    pub fn bump(&mut self, delta: i32) {
        self.count = self.count.saturating_add(delta);
    }
}
```

The doc comment becomes the generated Luau documentation, and each `@param`
line documents one argument.

The attribute also says who can use the command:

- `#[command(hidden)]` is for Rust alone, such as the handler of an event.
  Scripts do not see it.
- `#[command]` is for scripts and for keys. The command palette shows it only
  while a key runs it.
- `#[command(label = "Start again", group = "Counter")]` is for a person as
  well. The palette then offers it without a key too, as "Start again" under
  "Counter", if it needs no argument and returns nothing. The group defaults to
  the name of the widget in words.

The `Widget` impl draws the widget, adds a status bar, and joins the focus
chain. `Hello` handles no keys, so it keeps the default `accepts_key`, which
declines every key. A widget that reads raw keys says which keys it takes in
`accepts_key` and acts on them in `on_key`, so help and automation can report
exactly which binding a key reaches:

```rust
impl Widget for Hello {
    fn layout(&self) -> Layout {
        // The footer bar keeps the last row, so align the greeting above it.
        Layout::fill()
            .direction(Direction::Column)
            .align_vertical(Align::End)
    }

    fn render(&mut self, render: &mut Render, context: &dyn ViewContext) -> Result<()> {
        render.push_layer("hello");
        let area = context.view().view_rect_local();
        render.fill("background", area, ' ')?;
        render.text("greeting", area.line(0), "Hello, Canopy!")?;
        render.text("count", area.line(1), &format!("count: {}", self.count))
    }

    fn on_mount(&mut self, context: &mut dyn Context) -> Result<()> {
        context.add_child(
            context.node_id(),
            StatusBar::new()
                .with_left(Text::new("hello"))
                .with_right(KeyHint::for_command(Root::call_toggle_help(), "help")),
        )?;
        context.set_focus(context.node_id()).map(|_| ())
    }

    fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
        true
    }
}
```

A `Register` impl registers the type's commands. It runs before the API is
finalized, and it never touches the widget tree:

```rust
impl Register for Hello {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()
    }
}
```

`CanopyBuilder` runs setup in three ordered phases. `configure` receives a
`Setup` handle, which registers commands, bindings, fixtures, and the initial
styles before API finalization. Named `script` and `script_file` sources run
next. `assemble` then creates the widget tree on the finalized `Canopy`:

```rust
/// Create the full Canopy application.
///
/// A `home` holding `init.luau` is mounted as the trusted user configuration;
/// otherwise the application runs [`DEFAULT_CONFIG`] alone. Headless and API
/// launch modes pass `None` so they never read user state.
pub fn create_app(home: Option<&ConfigHome>) -> Result<Canopy> {
    CanopyBuilder::new()
        .configure(|setup| {
            Root::register(setup)?;
            Hello::register(setup)?;
            setup.widget_styles(install_styles);
            Ok(())
        })
        .assemble(|canopy| {
            Root::new().install(canopy, Hello::new())?;
            Ok(())
        })
        .user_config(home, DEFAULT_CONFIG)
        .build()
}
```

`user_config` comes from `canopy_mcp::UserConfig`. The defaults that it takes
are compiled into the binary:

```rust
/// Default configuration, which binds the default keys. The user's `init.luau`
/// runs it as `canopy.default_config()`, and it runs alone without that file.
pub const DEFAULT_CONFIG: &str = include_str!("default_config.luau");
```

The phase order matters because commands must exist before any binding names
them. `build()` consumes the builder and returns no application on failure.

`build()` does not run startup or prepare a frame. The first runtime
preparation runs startup scripts, calculates geometry, and then calls
`on_start`.

## 3. Launch

One `AppFactory` serves every launch mode. It pairs `AppMetadata` with a
closure that builds a fresh application on demand. The library builds it, so
`src/main.rs` and the tests share one factory. The constant `APP` is the name
`"hello"`, which the metadata and the configuration home share:

```rust
/// Return the factory that builds the application for each run, with the
/// user configuration of `home`.
///
/// The counter lives in the widget tree, so each run owns its state and the
/// factory declares [`ResetPolicy::Isolated`].
pub fn factory(home: Option<ConfigHome>) -> AppFactory {
    AppFactory::new(
        AppMetadata {
            app: APP.into(),
            reset: ResetPolicy::Isolated,
        },
        move || create_app(home.as_ref()).map_err(McpError::app),
    )
}
```

`src/main.rs` parses the arguments and launches. `LaunchArgs`, from the `clap`
feature of `canopy-mcp`, holds the arguments that every application takes, and
`resolve` turns them into a mode and a configuration home:

```rust
use std::process::ExitCode;

use anyhow::Result;
use canopy_mcp::{LaunchArgs, launch};
use clap::{Parser, Subcommand};

/// Minimal Canopy application.
#[derive(Debug, Parser)]
#[command(author, version, about)]
struct Args {
    /// Headless operation.
    #[command(subcommand)]
    command: Option<Command>,

    /// The arguments of every Canopy application.
    #[command(flatten)]
    launch: LaunchArgs,
}

/// Headless command modes.
#[derive(Debug, Subcommand)]
enum Command {
    /// Serve headless MCP automation over stdio.
    Mcp,
}

fn main() -> Result<ExitCode> {
    let args = Args::parse();

    // The API and the defaults are properties of the application itself, so
    // they are printed without user state.
    if args.launch.api {
        print!("{}", hello::create_app(None)?.script_api()?);
        return Ok(ExitCode::SUCCESS);
    }
    if args.launch.default_config {
        print!("{}", hello::DEFAULT_CONFIG);
        return Ok(ExitCode::SUCCESS);
    }

    // Headless mode resolves no home, so automation runs stay hermetic. An
    // interactive first run writes a file for the user's own changes.
    let headless = matches!(args.command, Some(Command::Mcp));
    let run = args.launch.resolve(hello::APP, headless)?;
    run.write_stub(hello::APP);

    Ok(launch(hello::factory(run.home), run.mode)?)
}
```

`ResetPolicy` tells automation how domain state behaves between evaluations:

- `Isolated`: each factory call owns independent state. Declare this when the
  application keeps all state in its widget tree.
- `External`: state lives outside the widget tree, in a database or on the
  filesystem. Declare this and register a fixture that resets it.

`hello` keeps its counter in the widget tree, so it declares `Isolated` and
registers no fixture. An application that owns a database or writes files
declares `External` and registers a reset fixture with
`Setup::register_fixture` inside `configure`. Automation then applies that
fixture to return the application to a known state between evaluations.

The command line chooses a `LaunchMode`, and nothing else changes between modes.
`Run` starts the interactive terminal UI. `--mcp SOCKET` adds live MCP
automation to it, and its `RunOptions` set the terminal input behavior. An
application that needs other options than the default builds the mode itself.
`HeadlessMcp` serves automation over stdio, and refuses `--mcp` and
`--config-home`. The binary answers `--api` and `--default-config` itself, before
it resolves the launch, because each application builds and prints them in its
own way. It also declares the `mcp` subcommand itself, which can take arguments
of its own.

At this point `cargo run -p hello` renders the application.

Read [Fixtures](./fixtures.md) for the fixture inventory and reset contracts,
and [Agent loop](./agent-loop.md) for the automation protocol.

## 4. Automate

`.canopyctl.toml` tells `canopyctl` how to start the application:

```toml
[app]
headless = ["cargo", "run", "-p", "hello", "--", "mcp"]
run = ["cargo", "run", "-p", "hello", "--"]
mcp_args = ["--mcp={socket}"]

[smoke]
suite = "smoke"
fail_fast = true
timeout_ms = 5000
```

A key that `canopyctl` does not know is an error.

Headless and API modes must never read or create user state. A smoke run that
reads a developer's keymap fails on a different machine, and one that writes a
keymap edits real files. The `mcp` subcommand is hermetic by construction: it
resolves no configuration home, so the headless command needs no extra flag.

`canopyctl` spawns the application from the directory that holds
`.canopyctl.toml`, and `mcp_args` substitutes `{socket}` for the live socket
path. The sockets of a run go to `tmp/` beside `.canopyctl.toml`, or to the
directory that `[app].socket_dir` names, relative to that file. A Unix socket
path holds at most 103 bytes on macOS and 107 on Linux, and the longest name
that `canopyctl` adds is about 36 bytes, so keep that directory short.

Each script in `smoke/` is one test. Scripts call commands, send keys, and
assert:

```luau
local root = canopy.node_info(canopy.root())
canopy.assert(root.name == "root", "expected the framework root")

local node = canopy.find_node("**/hello")
canopy.assert(node ~= nil, "hello widget should be mounted")
canopy.assert(canopy.focused() == node, "hello widget should have focus")

canopy.assert(canopy.shows("Hello, Canopy!"), "greeting should render")
canopy.assert(canopy.shows("count: 0"), "counter should start at zero")

hello.bump(2)
canopy.assert(canopy.shows("count: 2"), "a command call should update the counter")

canopy.send_key("+")
canopy.assert(canopy.shows("count: 3"), "a bound key should run the command")
```

The widget name is the script global, so `hello.bump(2)` calls the command. Do
not name a local variable after the widget, because the local hides the global.

Run the suite from the workspace root against the sibling checkout:

```sh
cargo run --manifest-path ../canopy/Cargo.toml -p canopyctl -- smoke
```

Run the same suite as a Rust test so `cargo test` covers it. The suite lives at
the workspace root, so the test walks up out of the crate directory to reach it:

```rust
#[test]
fn luau_smoke_suite_passes() -> Result<()> {
    let suite_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../smoke");
    // The suite never mounts a user script root, so a run cannot
    // depend on or modify developer configuration.
    let result = run_suite(&hello::factory(None), &SuiteConfig::new(suite_dir))?;
    assert!(result.success(), "{result:#?}");
    assert_eq!(result.scripts.len(), 1, "all checked-in smoke scripts ran");
    assert!(result.scripts.iter().all(|script| {
        script.outcome.metadata.app == "hello"
            && script.outcome.metadata.reset == ResetPolicy::Isolated
    }));
    Ok(())
}
```

## 5. User configuration

A user's Luau configuration lives in a configuration home: a directory that may
hold `init.luau`. `LaunchArgs::resolve` finds it: an explicit `--config-home`,
then the `<APP>_CONFIG_HOME` environment variable, then `$HOME/.<app>`. An
empty variable counts as unset. The variable of an app such as `my-app` is
`MY_APP_CONFIG_HOME`. Headless MCP resolves no home, so automation runs are
hermetic by construction, and `--no-config` opts out anywhere else.

The configuration of a user is a layer over the defaults of the application.
`CanopyBuilder::user_config(home, defaults)` registers `defaults`, which any
script then runs as `canopy.default_config()`. When the home holds `init.luau`,
`user_config` mounts the home as the trusted `@user` root, and that file alone
decides what runs. Without the file, the application runs the defaults alone.

Both scripts follow the startup-script contract: they define `setup()` and keep
every effect inside it. A mounted script runs with the application's full native
authority. See [Scripting](./scripting.md) for the mount, trust, and module
resolution rules.

`src/default_config.luau` is the default configuration. `root.default_bindings()`
installs the framework defaults, including `Ctrl+g` for contextual help and
`F1` for the command palette.
`canopy.keymap` binds each entry's keys to an action, and
`command.hello.bump(1)` is a typed command value with its arguments:

```luau
-- Hello's default configuration, which canopy.default_config() runs.
--
-- Your own configuration is ~/.hello/init.luau. The first interactive run writes
-- one that calls canopy.default_config(), and your changes go after that call.
-- Set HELLO_CONFIG_HOME to read the file from another directory.

function setup()
    root.default_bindings()

    canopy.keymap({
        { key = "+", description = "Count up", action = command.hello.bump(1) },
        { key = "-", description = "Count down", action = command.hello.bump(-1) },
    })
end
```

Nothing writes to the home unless the application opts in. Hello opts in with
`Launch::write_stub`, which writes a first `init.luau` on an interactive run when
none exists. An edited file is never replaced. The first file calls
`canopy.default_config()` in its `setup()`, so it acts as no file does, and
comments show how to move a key after that call. It holds no copy of the defaults,
so the user gets the keys that a later release adds. A comment names the command
that prints the defaults, `hello --default-config`. When the file cannot be
written, the run warns on stderr and goes on.

Give tests a temporary home so they never touch the developer's real
configuration:

```rust
#[test]
fn the_file_of_a_first_run_loads_the_default_bindings() -> anyhow::Result<()> {
    let directory = tempdir()?;
    let home = ConfigHome::new(directory.path());
    assert!(home.write_stub("hello --default-config")?);
    let canopy = create_app(Some(&home))?;
    let mut harness = Harness::from_canopy(canopy, Size::new(40, 6))?;
    harness.render()?;
    harness.script(
        r#"
        canopy.send_key("+")
        canopy.assert(
            canopy.shows("count: 1"),
            "the user + binding should run the command"
        )
        canopy.send_key("-")
        canopy.assert(
            canopy.shows("count: 0"),
            "the user - binding should run the command"
        )
        "#,
    )?;
    Ok(())
}
```

## 6. Shared target directory

An external application compiles Canopy twice by default: once into its own
target directory, and again in the Canopy checkout when `canopyctl` builds.
Each copy costs several gigabytes.

Point both at one directory in `.canopyctl.toml`:

```toml
[app.env]
CARGO_TARGET_DIR = "../canopy/target"
```

`canopyctl` spawns the application from the directory that holds
`.canopyctl.toml`, so a relative value resolves against that directory.

Cargo shares artifacts only when both lockfiles resolve the same dependency
versions. If the versions drift, Cargo rebuilds into the shared directory and
nothing breaks.
