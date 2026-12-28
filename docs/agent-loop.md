# Agent Loop

Canopy automation is built around one typed Luau eval surface. A useful agent
session should read the surface once, arrange state through fixtures or
scripts, act through typed commands, observe through the script API, and save
any script that should become a repeatable smoke test.

## Trust and launch policy

Local scripts and automation can invoke every exposed native action, including
application commands, input, fixtures, and native modules. VM isolation does not
reduce that native authority. These interfaces do not provide read-only eval or
command allowlists.

Builder script roots use `ScriptTrust::Disabled` or `ScriptTrust::TrustedLocal`.
Disabled roots are not mounted, required, or executed. Register a trusted root
only when its contents have the same authority as the application user.

Passing `LaunchMode::HeadlessMcp` or `LaunchMode::Run { mcp_socket: Some(...) }`
to `launch` opts into trusted-local automation. An interactive run without a
socket opens no automation listener. The `options` field of `LaunchMode::Run`
is a `RunOptions` value that controls terminal input behavior, and whether copies
and URLs reach the desktop.

Low-level `serve_stdio` and `serve_uds` calls are explicit trusted-local
operations. Socket placement and host filesystem permissions are deployment
responsibilities: use a private directory accessible only to intended clients.
`serve_uds` takes over a socket that an ended app left at its path. It refuses a
socket on which an app still answers, and the launch then fails with an error
that names the path.
The launcher does not provide a first-use approval interface or an application
permission profile.

## Terminal interrupts

`canopy::terminal::runloop(canopy, options)` runs the terminal adapter. With
`RunOptions::default()`, Ctrl+C restores the terminal, dumps the node tree, and
returns status 130. Set `RunOptions::interrupt_dump` to `false` to exit without
the dump. `Setup::on_interrupt` installs a hook that takes each Ctrl+C before
any widget, dialog, or binding sees it. The hook returns whether it took the
interrupt, for example to stop running work, and the adapter exits on one that
the hook declines. `Canopy::take_interrupt` offers an interrupt to the hook as
the adapter does. `InterruptPolicy::RouteToApplication` delivers Ctrl+C through normal
input routing instead, including to embedded terminal widgets.

`RunOptions::emergency_exit` optionally specifies a separate exact `Key` match.
It exits with status 130 before widget dispatch and restores the terminal once.
TermGym routes Ctrl+C and reserves Ctrl+Alt+Q for emergency exit. Its key value
uses lowercase `q` with Ctrl and Alt modifiers, matching ordinary terminal input.
These policies do not change process signal handlers.

## Bootstrap

Start with the MCP `bootstrap` tool, or with `canopyctl bootstrap`, before
choosing actions. The payload includes the operating guide, an API source
inventory, an API digest, fixture metadata, current command availability, and a
compact script-journal summary.

The `metadata` record declares `app`, `execution`, `instance_id`, `screen`,
`reset`, `fixture`, and `api_digest`. Headless `fresh-app-per-eval` requests
reconstruct the UI and receive independent instance IDs. `live-session`
requests reuse the app and retain one instance ID across client reconnects.
Domain isolation comes from
the declared reset policy, never from UI reconstruction. A pre-build failure
can omit the API digest. Node tokens remain temporary references within a
session, not durable replay targets.

Top-level evaluations start at the root. `default_commands` reports root-relative availability, while `focus_commands`
reports focus-relative availability. Choose an explicit target when multiple
widgets share a command owner. Use `canopy.run(command.owner.name(...), node)` to
keep a selected owner stable across tree changes, or
`canopy.run(command.owner.name(...), "focus")` to follow focus.

Availability includes eligibility and missing event requirements. A disabled
reason can change between discovery and invocation. Inspect the structured
invocation error instead of assuming discovery reserves an action.

```sh
cargo run -p canopyctl -- bootstrap -- cargo run -p todo -- mcp :memory:
```

Inside Luau, use `canopy.api()`, `canopy.commands()`, `canopy.bindings()`,
`canopy.available_bindings(node?)`, and `canopy.fixtures()` when a scenario must
inspect the app in the same eval that acts on it. `bindings()` returns the
complete registry. `available_bindings()` returns the effective key-binding
snapshot for one focus context.

## Fixtures

Fixtures are named states registered by the app, and an eval can request one. A
headless app starts from the fixture. For a live app, `canopyctl` applies the
fixture before the script, and the app keeps the state that the two leave.

```sh
cargo run -p canopyctl -- eval --fixture with_items \
  'return #canopy.fixtures() > 0' \
  -- cargo run -p todo -- mcp :memory:
```

Smoke scripts inherit fixtures from their directory name. A script under
`smoke/with_items/navigation.luau` runs after the `with_items` fixture is
applied.

For a script that fails, `smoke`, `replay`, and `gallery` print its error, its
type diagnostics with their lines and columns, its failed assertions, and its
logs. For a script that timed out, they also print the last screen. In the
report of `eval` and of the `script_eval` tool, `error.message` starts with the
line that failed, `error.traceback` holds the calls that led to it, and
`error.screen` holds the last screen.

## Eval Shape

Prefer one eval per scenario step: check availability, call commands, and
assert the result in the same Luau program. Use typed command calls and runtime
observation before coordinate input. This example runs after the `with_items`
fixture:

```luau
local todo_node = canopy.target("todo")
canopy.assert(todo_node ~= nil, "todo widget should be mounted")
canopy.assert(canopy.shows("Buy milk"), "fixture should render the first item")

todo.select_first()
todo.delete_item()

canopy.assert(not canopy.shows("Buy milk"), "deleted item should disappear")
```

Observation helpers are script-visible:

- `canopy.shows(text, within?)` for text assertions, and
  `canopy.find_text(text, within?)` for the cells of a text. Both can search
  only a node or a `Rect`.
- `canopy.screen_text(within?)` for the text of the frame, cropped to a node or
  a `Rect` when given one.
- `canopy.snapshot().cells` for styled cell assertions.
- `canopy.route_trace()` for the most recent key or mouse route. Each entry
  has a snake_case `kind`, such as `before_widget_binding` or `handled`. A
  route whose binding or widget handler failed ends with a `notice` entry.
- `canopy.notices()` for failures the app reported and survived, oldest first:
  a failed command or callback that a sent key ran, a widget handler, or a
  poll. Each record has a `message`, a `kind`, a `source`, and the `node` when
  known. The message of a failed script names its line, without the calls that
  led to it. A failed binding does not fail the evaluation that sent its key, so
  assert on the newest notice instead.
- `canopy.desktop_log()` for the newest 100 copies and the newest 100 URLs
  opened. A headless or hosted app keeps them there, and never touches the
  clipboard or the browser.
- `canopy.mode()` for the newest active mode, or nil when no mode is active.
- `canopy.bindings()` for the complete application and framework binding
  registry.
- `canopy.available_bindings(node?)` for effective keys, active modes, and the
  first framework group an open modal admits. The keys that a widget takes itself
  hide the bindings they shadow, so the key list is exact for the current
  state.
- `canopy.explain_key(key, node?)` to inspect the prospective route for one
  key before sending it: the examined steps and the decisive outcome. It is
  advisory; `canopy.route_trace()` reports what actually happened.
- `canopy.send_key_checked(key, expectation)` to send a key only when the
  analyzed route matches a widget, binding, menu, or unhandled expectation. A
  mismatch is rejected without delivery.
- `canopy.diagnostic_dump(node?)` for tree, focus, binding, and route context.
- `canopy.script_journal()` for recent eval records.

For modal automation, inspect the application snapshot before opening the
modal. After opening, verify the framework group and focused modal node. Then
close the modal and verify the exact focus before sending the next application
input. A modal that admits no framework group, such as a `Prompt`, reports none,
as an application without a modal does. Verify the focused node alone there.

```luau
local origin = canopy.focused()
canopy.assert(origin ~= nil, "the app must have focus")
if origin == nil then
    return
end

local before = canopy.available_bindings(origin)
canopy.assert(before.framework_group == nil, "help must not be open yet")

canopy.send_key("ctrl-g")
local modal = canopy.available_bindings()
canopy.assert(modal.framework_group == "root.help", "help must isolate its bindings")

canopy.send_key("ctrl-g")
canopy.assert(canopy.focused() == origin, "help must restore exact focus")
```

Use `canopy.wait_for(fn, timeout_ms?)` to observe asynchronous state. Waits
subscribe to snapshot publication and deadlines, then release runtime borrows
while parked. The shared driver continues terminal input, timers, node wakes,
and bounded native automation. Predicates resume after publication on a later
turn. The error of a wait that runs out of time names its line and the lines of
the helpers that called it, as in `waiting at canopy:12, called from canopy:40`.

Only one top-level evaluation may be active. Concurrent evaluation and module
reload receive `ScriptBusy`. Live automation submits typed evaluation tickets and
awaits completion outside the UI thread. Cancellation targets the ticket's `EvalId`.
The original ticket reports cancellation after runtime preparation.

## Startup Shape

Reusable app/user/project startup scripts are typed roots with an obligated
`setup: () -> ()` global. Top level startup code should import modules and
build pure locals; bindings, mode changes, and command calls belong inside
`setup()`. Canopy runs app-registered startup scripts first, then
`@user/init.luau`, then `@project/init.luau`. Required modules loaded by those
roots keep the ordinary `.d.luau` conformance contract and do not need their
own `setup`.

## Inspect a frame

Headless runs use precise cell borders by default. Set `--frame-mode` on
`eval`, `smoke`, or `gallery` to change the layout. The MCP tools
`script_eval` and `screenshot` take the same names in `frame_mode`.

| Mode | Outline | Scrollbar target |
| --- | --- | --- |
| `glyphs` | Text cells | A cell on the rule |
| `gutters` | Graphical strokes | A reserved cell, with cell input |
| `precise` | Graphical strokes | A reserved cell, with pixel input |

```sh
cargo run -p canopyctl -- eval --frame-mode precise \
  'local s = assert(canopy.snapshot()) return { s.frame_mode, #s.borders }'
```

For interactive checks, run `cargo run -p gyms -- box` from the workspace
root. Press **b** for the frame laboratory. Press **1** for Help and
**2** for a second dialog. Use **a**, **d**, **Up** and **Down** to move
the front dialog one cell. Hold **Shift** with an arrow to resize it.
Press **i** to magnify the selected cell. The lens simulates the pixels.

Use **m** to change the drawing mode. On a live terminal, Auto honors
startup settings and the latest probe. A temporary switch to glyphs
keeps the negotiated mouse units. Headless previews also offer gutters.
Press **v** to step the video and **t** to move the thumb.

In the inspector press `i` to cycle frame details and `t` to trace the
current cell. Use Left and Right for columns and Shift-Up and Shift-Down
for rows. The trace describes the last Canopy publication. Compare it with
the receiving terminal's border runs to check that the receiver stored it.

In the box gym press `b` for the lab, `1` for Help and `2` for a second
dialog. Move with `a`, `d`, Up and Down. Shift and the arrow keys resize.
Use `c` for placement, `k` for tab colors, `t` for the thumb, `v` for
the next video frame and `i` for simulated magnified pixels. Press `m`
to switch modes. A live session returns to the latest probe on Auto
and still respects `--glyph-frames`. Headless mode can simulate all three
layouts. Changing mode cancels an active drag.

Press `h` to open a scrolling dialog, then `,` or `.` to move one column
at a time. The canvas is four times as wide as the viewport, so the thumb
moves about a quarter cell per step. Press `h` again for bare scrollbars
on both axes and once more to turn scrolling off. Use `g` for clearance. For patterned
rails, cycle `r` to zero and press `s`. Press `0` to reset the scene.
The [box gallery](gallery/index.html#box-scroll@80x24) shows both ends
over text, a crossing at a divider, minimum clearance and each rail style.

To reproduce a Help crossing from a script, start the box gym and run
the same named actions as the offscreen fixture.

```lua
local gym = assert(canopy.find_node("**/box_gym"))
for _, action in {"base", "help", "thumb", "blank", "move"} do
    canopy.run(command.box_gym.action(action), gym)
    canopy.prepare()
end
```

See [Testing](./scripting.md#testing) for the border runs, caption text,
and track intervals in the snapshot. PNG screenshots and gallery images
draw the runs with the same pixel geometry as Itty.

## The interactive app

A headless app is not the app a person runs. It has no terminal, so keys skip
terminal input parsing, and an app can run headless services in place of its
interactive ones. To check behavior as a person sees it, host the interactive
app in a terminal that canopyctl owns:

```sh
SOCK=$(cargo run -p canopyctl -- run --pty 120x40 --detach)
cargo run -p canopyctl -- keys --socket "$SOCK" ctrl+g --screen
cargo run -p canopyctl -- keys --socket "$SOCK" esc :/needle enter
cargo run -p canopyctl -- screen --socket "$SOCK"
cargo run -p canopyctl -- eval --socket "$SOCK" 'return canopy.mode()'
cargo run -p canopyctl -- stop --socket "$SOCK"
```

`run --pty WIDTHxHEIGHT` starts the configured `[app].run` command, or the
command after `--`, in a pseudo-terminal behind an Itty terminal emulator.
`--detach` returns once the app serves automation and prints its live socket.
The host serves a control socket beside it, at the socket path plus `.term`.

By default the test terminal offers cell borders and pixel mouse input.
Set `--frame-mode` on `run --pty` or `frame_mode` on the MCP `launch` tool.
Use `glyphs` to simulate a terminal without either extension.
Both edge modes offer cell borders at 9 × 18 pixels per cell. Only
`precise` also offers pixel mouse input. The application negotiates its mode
with the terminal. To force text borders, start the app with `--glyph-frames`.
A live evaluation cannot override the layout.

```sh
SOCK=$(cargo run -p canopyctl -- run --pty 60x12 --frame-mode gutters --detach)
cargo run -p canopyctl -- screen --socket "$SOCK" --borders
cargo run -p canopyctl -- stop --socket "$SOCK"
```

`screen --borders` reads the terminal grid after it receives the frame.
It prints a JSON array of decorated cells. Each entry contains the zero-based
column `x`, row `y` and the terminal’s border attributes. A native Canopy
frame uses one `junction` per decorated cell. The ordinary `segments`
are empty. Compare the result with the runs in `canopy.capture().borders`. In Rust, use `TermCommand::frame_mode` before startup
and inspect the terminal grid with `TermHost::borders`.

`keys` presses its input in order, through the terminal. Each entry is a key,
such as `j`, `enter`, `esc`, `up`, or `ctrl+c`, or `:` and text to type as it
stands, such as `:/needle`. A lone `:` presses the colon key. An entry of
`paste:` and text, such as `$'paste:one\ntwo'`, pastes the text at once, as the
paste key of a terminal does. `--screen` prints the screen once the app has
drawn the keys, and `screen` prints it at any time. `--until TEXT` on either
waits until the screen shows the text, for a result that arrives later, such as
a worker's. `stop` hangs up the terminal, which ends the app.

`bootstrap`, `fixtures`, `api`, `eval`, `smoke`, and `replay` start a headless
app, from the configured `[app].headless` command or the command after `--`.
`--socket` makes each of them read a live app instead, such as the hosted one. A
live app keeps the size of its terminal, so `eval` refuses `--screen` with
`--socket`.

The terminal belongs to the host and not to a person, so the host sets
`CANOPY_LOG_DESKTOP` in the environment of the app. What the app copies, and the
URLs that it opens, then stay in its desktop log, as in a headless run.

The host never judges from elapsed or quiet time whether the app is done. It
starts once the app reports ready: it listens on a socket that it names in
`CANOPY_READY_SOCKET`, and `canopy_mcp::launch` connects to it once the live
automation socket accepts connections. `canopyctl run` waits on the same signal
before it applies a fixture. Ready means the app takes input, not that it has
prepared its content: an app that loads a document in the background may still
be loading it. Wait for content with `screen --until TEXT`, or a script that
waits on the app's own readiness, before keys that depend on it. After it sends
keys, a paste, or a click, it waits on the live socket until
`canopy.input_count()` has risen by what it sent: each key, paste, and press
counts one. A bare escape goes alone, and the next key waits until the app has
taken it, because a terminal reads an escape and the key after it in one read as
that key with Alt. To read the screen, the host calls `canopy.terminal_apc` with
a marker payload, which the app writes to the terminal after its frame, and
waits until the terminal has read the marker. Terminal output is ordered, so the
terminal has then read the frame. Its timeouts only turn a hang into an error.

Rust tests drive an app the same way through the `canopy-term` crate, which
canopyctl uses. `TermHost::start` runs a command in a terminal, with
`{socket}` in its arguments replaced by a live automation socket, and
`keys`, `click`, `screen`, `screen_until`, and `eval` drive and read it. `click`
sends the mouse report of a terminal for one cell of the screen. A package
tests its own binary through `env!("CARGO_BIN_EXE_<name>")`; see
`examples/gyms/tests/terminal.rs`. Use such a test for what headless input
skips: the parsing of keys, pastes, and mouse reports, input timing, and
interactive services.

`canopyctl mcp` has the same tools. `launch` hosts the app and connects the
script tools to it; `keys` and `screen` drive and read its terminal; and
`disconnect` stops it. An idle server stops its app after the `[mcp]`
`idle_shutdown_after_secs` setting, 1200 seconds by default, and keeps
serving. A tool call that runs, such as a `launch` that builds, counts as
activity until it ends. After an idle release, the next call starts a
headless app again, connects again to the socket of a live app, or fails
for a launched app until `launch` starts it again. An explicit `disconnect`
leaves nothing to follow, so the next call starts a headless app.

A `script_eval` can run for the whole of its `timeout_ms`. Without one, the
call fails after 30 seconds. While `launch` waits for the app, it reports the
last line of the app's terminal as progress, such as the crate that Cargo
builds. A call ends when the host cancels it or disconnects: the script stops
in the app, and an app that `launch` still waits for is killed. The next call
does not wait for the cancelled one.

The global `-C DIR` option runs canopyctl as if started in `DIR`, so
an MCP configuration can select an app by its `.canopyctl.toml`. This
repository's `.mcp.json` registers a server for each example.

## Screenshots

The `screenshot` tool of `canopyctl mcp` draws the app's current frame as a PNG
image, for what text does not show, such as colors and alignment. A line of text
beside the image gives its size in cells and in pixels, and the characters that
the screenshot font lacks, which show as boxes. Moving cells show at rest, as in
the gallery.

`source` is Luau that runs first, and its return value is ignored. A headless
app starts new for each call, so the source brings it to the state to draw:

```json
{ "fixture": "with_items", "source": "canopy.send_key(\"ctrl-g\")" }
```

`fixture`, `screen`, and `timeout_ms` are as in `script_eval`. A live app, such
as one that `launch` started, is drawn as it is, at the size of its terminal,
and it refuses any other `screen`. A source that fails returns its evaluation
report, with its diagnostics, and no image.

The MCP server of an application has no such tool, so register `canopyctl mcp`
to have it. To write images to files, use the gallery below.

## Replay

Save an eval as a replay file when it captures a useful interaction:

```sh
cargo run -p canopyctl -- eval \
  --replay-out tmp/todo-delete.json \
  --fixture with_items \
  'todo.select_first(); todo.delete_item(); return canopy.screen_text()' \
  -- cargo run -p todo -- mcp :memory:
```

The replay file uses `canopy.replay/1` and records application/API identity,
execution mode, screen size, fixture and reset contracts, and ordered steps.
Each step pairs source code with its expected success or failure. Headless
replay also uses the recorded frame mode when the evaluation selected one.

```sh
cargo run -p canopyctl -- replay tmp/todo-delete.json \
  -- cargo run -p todo -- mcp :memory:
```

Use `--socket PATH` for a live target. Replay checks compatibility and fixture
availability before applying a fixture or executing sources. `--allow-mismatch`
reports compatibility overrides; malformed envelopes, invalid viewports, and
missing fixtures remain errors. `--include-failed` executes recorded expected
failures and compares the result with their expectation.

Each fresh-app step is a
separate eval; put a stateful sequence into one eval source when its steps must
share a fresh app. Live replay applies its fixture through `apply_fixture`, then
runs against the same live session. A script applies a fixture itself with
`canopy.apply_fixture(name)`, in a fresh app and in a live one.

Live fixture callbacks must use native mutation or typed dispatch. They execute
inside a runtime turn, so a nested synchronous eval returns `ScriptBusy`.
Run top-level scripts through `script_eval` after applying the fixture.

When a replay becomes part of the permanent workflow, move the Luau body into a
smoke script under the relevant fixture directory and run `cargo xtask smoke`.

## Gallery

A gallery shows the screens of an app as images, for review by a person or an
agent. `canopyctl gallery` runs each gallery script at each screen size against
a fresh headless app, draws the shots that the script takes as PNG images, and
writes a viewer, `index.html`, beside them. `canopy.shot` takes a shot: it
prepares pending changes, then records a capture of the screen under an `id`,
with an optional `title` and `caption`:

```luau
canopy.send_key("ctrl-o")
canopy.shot("options", {
    title = "Options menu",
    caption = "Ctrl-O opens the options menu.",
})
```

The `id` names the image files. It holds ASCII letters, digits, `-`, and `_`,
and no other shot of the gallery has it. The gallery ignores the return value
of a script. A script that takes no shot is a failure.

The `[gallery]` section of `.canopyctl.toml` sets the defaults:

| Key | Default | Meaning |
| --- | --- | --- |
| `suite` | `gallery` | Directory of gallery scripts. |
| `out` | `tmp/gallery` | Directory of the images and the viewer. |
| `sizes` | `["100x30"]` | Screen sizes as `WIDTHxHEIGHT`. |
| `timeout_ms` | none | Per-script timeout. |
| `font_size` | `14` | Font size in pixels, before the scale. |
| `scale` | `2` | Image pixels for each pixel of the font size. |
| `title` | the config directory name | Title of the viewer. |
| `setup` | none | Command that builds the run's fixture. |
| `headless` | `[app].headless` | Command that serves the gallery. |

An app whose screens need files on disk builds them with `setup`. Before the
app starts, `canopyctl` makes a temporary directory, runs `setup` with the
directory as its last argument, and waits for it to end. `{fixture}` in an
argument of `headless` stands for the directory, so the app can serve it. The
directory goes after the run. A failed setup fails the run before the app
starts. The setup can also build the app, so it serves within the startup
deadline:

```toml
[gallery]
setup = ["cargo", "run", "-p", "xtask", "--", "gallery-fixture"]
headless = ["cargo", "run", "-p", "app", "--", "mcp", "{fixture}/tree"]
```

`--size`, `--suite`, and `--out` replace the defaults for one run. A relative
path of `--suite` or `--out` starts at the current directory, and a path in
`.canopyctl.toml` at the directory of that file. Explicit script paths, which
are relative to the suite, run only those scripts, and keep the pages of the other scripts
from the last run, unless the font size or the scale changed. The run
publishes into `out` only after every image is written, and only over a
gallery or an empty directory. It publishes even when a script fails: the
gallery keeps the shots that the script took, the viewer lists each failure,
and the command exits with a failure status. The viewer also names each
character that the screenshot font lacks, which shows as a box.
