# Fixture Inventory

Canopy fixtures are named, reproducible application states. Automation uses them
in three ways:

1. Headless MCP evaluation may pass `fixture` with `script_eval`.
2. Live MCP sessions apply a fixture first, then evaluate scripts against the
   running app. `canopyctl` makes both calls for a live eval that names a
   fixture.
3. A script applies a fixture to the app that it runs in with
   `canopy.apply_fixture(name)`.

## Execution and reset contracts

Each bootstrap and eval response includes `metadata` with the application name,
execution mode, instance ID, screen size, reset policy, applied fixture, and API
digest. The modes are `fresh-app-per-eval` and `live-session`. A fresh UI does
not imply fresh domain data. Each headless eval receives a new instance ID; a
live listener keeps its ID across evaluations and client reconnects.

Factories declare identity and reset behavior with
`AppFactory::new(AppMetadata { app, reset }, build)`.
`ResetPolicy::External` permits persistent domain state, and `Isolated`
declares independent state per factory call. Every application integration
supplies its own declaration.

Todo declares `isolated` for `:memory:` and `external` for file databases. A
headless evaluation reports the declared policy. A live session reports
`external`, whatever the declaration, because the domain state of a running
application outlives any one evaluation. An explicitly applied fixture is
reported separately, in `metadata.fixture`: a headless request names the fixture
it applied, and a live session names the last fixture that the `apply_fixture`
tool or a script applied before the evaluation. Reconnecting never resets domain
state. Failed fixture calls do not change the reported fixture.

Live fixture callbacks execute inside a runtime turn. They must use native
mutation APIs or typed command dispatch. Starting a synchronous top-level eval
from that callback returns `ScriptBusy`; execute subsequent scripts through
`script_eval` after the fixture completes. The same holds for a fixture that a
script applies, in a headless app too. Headless fixture setup runs before
the eval turn and can use synchronous evaluation. Fixtures intended for both
adapters should use native setup code.

Headless bootstrap and eval requests accept an optional
`screen: { width, height }`, defaulting to 120 by 40 cells. Empty or excessive
dimensions fail before factory construction. App-specific render limits are
checked before fixture application. Live requests can confirm their current
screen size but cannot resize it. Smoke suites accept the metadata-bearing
`AppFactory` directly and preserve its declaration in every outcome.

## Todo Example

The Todo example is the reference workflow suite for CLI, MCP, and widget smoke
coverage.

| Fixture | State | Covered Workflows |
| --- | --- | --- |
| `empty` | Fresh store with no todo items. | Add an item through the prompt and verify the list updates. |
| `with_items` | Store seeded with representative todo items. | Navigate the list and delete an item; change the order and the wrapping through the options, and open their panel; find and run a command in the palette. |
| `modal_open` | Store seeded with items, and the prompt for a new item open and empty. | Verify the prompt is visible and its field has focus. |

Root-level smoke scripts run without a fixture:

| Script | Purpose |
| --- | --- |
| `bootstrap.luau` | Verify the app starts, renders, mounts the todo tree, and takes focus. |
| `fixtures.luau` | Verify the fixture catalog is visible to Luau automation. |
| `help_modal.luau` | Verify the global help binding isolates application bindings, focuses the binding list, pages, searches into a menu and names the chain, and restores exact focus on close. |

Fixture directories map directly to fixture names. For example,
`examples/todo/smoke/with_items/navigation.luau` runs after applying the `with_items`
fixture.

## Guardrails

`cargo xtask smoke` lists the `.canopyctl.toml` files that Git tracks and runs
the configured smoke suite of each. It first builds canopyctl and every app with
one Cargo command, then starts the programs of that build, so the
`[app].headless` command of a suite must be `cargo run -p PACKAGE -- ARGS`. Six
suites are tracked: those of Hello, Reader, Todo, and Gyms, and the
`markdown-smoke` and `table-smoke` suites of Gyms. New
examples should add a `.canopyctl.toml`, at least one root smoke script, and
fixture-specific scripts for every non-trivial state they register.

`cargo xtask smoke` is the executable guardrail for this inventory. That keeps fixture
coverage visible when examples and smoke scripts change.
