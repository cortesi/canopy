# Canopy Scripting

Canopy scripts are Luau programs evaluated against a finalized `Canopy` app.
They are automation code, not a separate runtime. Scripts inspect and mutate
the same tree, commands, bindings, focus, layout, render buffer, and fixtures
that Rust code uses.

## Generated API

`CanopyBuilder::build()` finalizes the script API. Finalization seals the
command surface and renders the app's `.d.luau` definition text.
`Canopy::script_api()` returns that text, and Luau `canopy.api()` returns the
same text to scripts.

Canopy renders the file from the same native modules it installs on the script
surface, in install order:

1. The header comment in `crates/canopy/luau/preamble.d.luau`.
2. The base `canopy` module, with its record types and the `canopy` global.
   Read the current type list from `canopy.api()` or
   `canopyctl api`.
3. One module per widget owner, carrying its command table and default-binding
   helper.
4. The `command` global, with one constructor per node command grouped by
   owner. An owner named `command` fails API finalization.
5. Fixture comment lines.

The generated function signatures and the audited surface therefore cannot drift
apart.

Generated widget globals use the widget owner name. For a widget owner named
`editor`, commands appear as `editor.save(...)`, `editor.move_left(...)`, and
so on. An owner name that collides with a Luau keyword takes a `_cmd` suffix;
every other name is used unchanged.

Canopy renders command signatures from Rust command metadata. Primitive numbers
map to `number`, booleans to `boolean`, strings to `string`, `Option<T>` to
`T?`, vectors to `{T}`, and string-keyed maps to `{[string]: T}`. A struct that
derives `ScriptRecord` is a table type with the name, the fields, and the
documentation of the struct. An enum that derives `ScriptEnum`, or `OptionEnum`
of `canopy-options`, is a union of the names of its variants, under the name of
the enum. `#[script(name = "Mode")]` on the enum, or `#[option(name = "Mode")]`
for `OptionEnum`, gives the Luau type another name.

All commands share one set of type names. Two Rust types of one name fail API
finalization, and so does a type with a name that the `canopy` module declares or
that Luau has, such as `string`.

## Evaluation Model

Scripts run on the active app thread. A script callback may touch `Canopy` only
while Canopy has installed a script execution context for that stack frame. The
context is thread-local and stack-scoped. It is restored when callbacks return,
error, or panic.

Do not call script callbacks from arbitrary threads. Live MCP and other
automation entry points must marshal work back to the UI thread before touching
`Canopy` or `Core`.

The shared runtime driver polls detached Luau invocations. It releases application,
widget, and VM borrows between polls. Input, timers, node wakes, and bounded native
automation can progress while an evaluation waits. Resumed segments retain their
original script origin. Focus-targeted calls resolve current focus when invoked.

Only one top-level evaluation may run at a time. Another evaluation or module
reload fails with `ScriptBusy`. Live callers submit an `EvalRequest::new(source)`,
optionally with a `timeout`, through `AutomationHandle::submit_eval` and await
the returned `EvalTicket` outside the UI thread. An evaluation always starts at
the root. Its completion, an `EvalOutcome`, is the one channel for the value or
error, logs, assertions, shots, and typecheck diagnostics: a source that fails
to typecheck completes at once with its diagnostics and never runs. Completion
arrives through the original ticket after runtime preparation.
Dropping its completion receiver cancels queued or active work. Active work wakes
the UI driver and records cancellation on the next turn.

Synchronous script entry points use Ruau's cached blocking runtime. This includes
`Canopy::eval`, `eval_script`, builder binding/config scripts, and startup hooks.
Current-thread Tokio tasks and `LocalSet` callers must construct, use, and drop
the entire application on a blocking worker. An entered runtime outside a running
task, as used by the terminal adapter, is supported. `eval_with_cancellation`
accepts a cancellation future and leaves the application reusable after cancellation.

The headless MCP server runs factory operations on at most four blocking workers.
Each worker owns its application from construction through destruction. Cancellation
and connection-input closure stop queued work or signal a running evaluation.
Workers retain their capacity permits until native work returns. Live MCP uses
the same transport signals to drop evaluation tickets on the UI driver.

Script-created node IDs, binding IDs, and function handles are runtime
capabilities. They are valid only while the app, node, script host, and
registry entry remain live. Removing a node invalidates its `NodeId`. Unbinding
a script callback releases the function handle after the active callback stack
unwinds.

## Commands

A command is a typed operation that a widget type owns. A node takes the
commands that its widget type registered, whatever the node is called: an input
named `find_field` still takes `input.left()`. The types of a generic widget
share their commands: `selector.choose()` acts on the selector that it reaches,
whatever its items are. An application registers each type that it mounts. A
call that reaches only a widget of an unregistered type fails with the kind
`unregistered_type`.

Luau reaches a command in two forms:

- `owner.command(...)` runs the command now. It dispatches from the script
  origin, which is the root for a top-level evaluation and the route node for
  a binding.
- `command.owner.command(...)` builds a `CommandCall` value and runs nothing.
  `canopy.run` runs the call now, and a binding runs it later.

Both forms take positional arguments. A table is always one argument, even
when its keys match parameter names.

`canopy.run(call, target?)` gives a call a target, and returns the result of the
command, or nil when the command returns nothing:

- With a node, exactly that node runs the command, also when it is hidden. A
  node that is gone is an error of the kind `node_invalid`, and a node that does
  not own the command is one of the kind `wrong_owner`. `canopy.run` never
  searches for another node.
- With `"focus"`, the search starts at the node that has the focus when the call
  runs, or at the root when nothing has the focus.
- Without a target, the search starts at the script origin, as that of an owner
  function does. A nil target is no target. `canopy.find_node` returns nil when
  it finds no node, so assert its result before you pass it. Otherwise the search
  can run the command on another node.

A search takes the first owner in the subtree of its start, then the nearest
ancestor that is one. It skips a hidden node and everything under it. A search
that finds no owner is an error of the kind `no_target`.

```luau
local reader = assert(canopy.find_node("**/markdown"))
canopy.run(command.markdown.search_next(1), reader)
canopy.run(command.input.insert("text"), "focus")
```

The typechecker knows what each command returns, so
`canopy.run(command.markdown.ready())` is a `boolean`. The type of a call names
the result in a field `result`, which holds no value at run time. A helper that
passes a call on keeps the type:

```luau
local function on_reader<T>(call: CommandCall & { read result: T }): T
    return canopy.run(call, reader)
end
canopy.wait_for(function() return on_reader(command.markdown.ready()) end, 5000)
```

A record result has the type of its struct, such as `ObjectWindow`, and a wrong
field name fails the check. To order two fields of a record, as in
`window.offset < window.total`, declare the variable with the type. Without it,
the typechecker refuses the comparison:

```luau
local window: ObjectWindow = canopy.run(command.markdown.object_window(0, 20), reader)
canopy.assert(window.offset < window.total)
```

The result of a command that declares `any`, such as `options.get`, is `unknown`
to the typechecker. Give it a type before you read from it, as in
`local value: any = canopy.run(command.options.get("display.line_numbers"))`.

A `boolean` result on the left of `and` makes the whole expression a
`boolean | nil` to the typechecker, which `canopy.wait_for` does not take. Put the
call last in the condition, or compare its result with `true`.

`canopy.commands(target?)` takes the same targets, and reports what
`canopy.run` would find for each command. Each record has an `availability`. It
reports resolution in `available` and `target`, eligibility in `status` and
`disabled_reason`, and missing event requirements in `missing_requirements`.
Dispatch rechecks eligibility before invoking the command. An eligibility hook
can judge the arguments of a call, as a row of answers judges each answer by
its index. `canopy.commands()` names no call, so it judges such a command with
no arguments, and reports it disabled. Disabled state is not authorization and
cannot guarantee that an external operation will succeed.

Each record of `canopy.commands()` also has a `group`, the heading that a list of
commands puts the command under. A record has a `label` only when the author of
the command named it for a person, with `#[command(label = "..")]`. The command
palette offers a command without a key only with a label. The group is the owner
in words, unless `#[command(group = "..")]` sets another.

`#[command(hidden)]` marks a command that only Rust calls: the handler of an
event, the answer to a question, or the command of a framework key. It has no
function on its owner, no constructor, and no record in `canopy.commands()` or
in the bootstrap reply, and the rendered API does not declare a type that only
hidden commands use. Rust calls it through its `call_*` and `callback_*`
builders as any other command.

A script cannot test a hidden command. A test in Rust sends the event or the key
that runs it, or runs the call itself with `Context::dispatch_exact`.

Injected Rust parameters, such as context and events, are not supplied by
scripts. They are filled by command dispatch when available. Missing injections
fail the command.

Values crossing from Luau into command arguments follow one policy on
synchronous and asynchronous paths. Finite integral numbers in the `i64` range
become integers; other finite numbers remain floats; non-finite numbers fail
conversion. Strings must be valid UTF-8. Empty tables become maps, dense
positive integer tables become arrays, and string-keyed tables become maps.
Sparse, mixed-key, and unsupported-key tables fail with a path to the nested
value. An enum argument or result, such as a `FocusDirection`, is its variant
name in snake_case, such as `"down"`. Parsing ignores ASCII case, and the error
of an unknown name lists the names.

A record is a table with the field names of its struct as keys. An `Option`
field, and a field with `#[script(default)]`, may be absent or nil. Any other
field is required. A field that the record does not have is an error, which the
typechecker does not find. A failed conversion names the path of the wrong
value, such as `items[2].name`, and counts an index from 1. The options that the
`canopy` table takes are records too, so a wrong level in the options of
`canopy.notify` is an error at `options.level`.

Live `NodeId` userdata retains its process-local identity. A marshaled Node ID
token is only an external data record and does not reconstruct that identity.

## Bindings

A binding action is a `CommandCall`, a function, or the string name of a
registered intent. The `command` table holds one constructor for each node
command, grouped by owner. A constructor has the parameters of the owner
function and returns a `CommandCall`. `command.file_select.select_by(1)` builds
the call; `file_select.select_by(1)` runs the command at once. A constructor
checks its arguments, so a bad argument fails the binding call before it
installs a binding. In a strict script the typechecker finds the same errors
before the script runs. Keep functions for composed actions.

A widget that implements an intent registers it with `Setup::register_intent`
in its `Register` impl, before the script API finalizes. Registering the same
intent again is harmless. A second description for a name, and the name of a
built-in navigation intent, are errors. A string action names one of those
registered intents:

```luau
canopy.keymap({
    { key = "ctrl-x", description = "Clear text", action = "canopy.clear" },
})
```

An intent takes keys only and always runs `before_widget`, so an explicit
`phase = "after_widget"` on one is an error. The route offers it to the widget
at each route node. A widget that accepts it consumes the key, and a dormant
intent lets the route fall through to the next binding. An unregistered name
raises an error in `canopy.bind`, `canopy.keymap`, and `canopy.key_for`.
Registered names appear in the rendered `canopy.api()` and in
`canopy.bindings()` output.

Every application has the built-in navigation intents: `canopy.nav.up`,
`down`, `left`, `right`, `page_up`, `page_down`, `first`, and `last`. A cursor
widget (List, Selector, PickerList, TableView) moves its selection. Any other
node on the route whose view can move scrolls, as the wheel does, and a view
that cannot move declines. A widget that takes the key itself, such as an Editor
or an Input, keeps it: a letter stays text, and an arrow moves the caret. One
keymap serves every scrollable and cursor widget on the focus route, and
`nav.default_bindings()` binds it in every application:

| Keys | Intent |
| --- | --- |
| Up, `k` | `canopy.nav.up` |
| Down, `j` | `canopy.nav.down` |
| Left, `h` | `canopy.nav.left` |
| Right, `l` | `canopy.nav.right` |
| Page Up | `canopy.nav.page_up` |
| Page Down, Space | `canopy.nav.page_down` |
| Home, `g` | `canopy.nav.first` |
| End, `G` | `canopy.nav.last` |

These bindings have no path, so a binding with a path wins at the same node. A
modal that is scoped to its owner admits only bindings with a path inside the
owner, so a host that wants the keys there binds the intents at such a path.

Scripts and buttons move a List, a Selector, and a PickerList with their commands
`select_by`, `select_first`, `select_last`, and `page`. In a List without the
focus they move the selection, and leave the focus where it is.
`list.activate()`, `list.delete_selected()`, `list.toggle()`,
`picker.activate()`, `menu_list.activate()`, and `selector.choose()` act on the
selected row, and are disabled without one. `list.check_all()` and
`list.clear_checks()` act on every row, and are disabled for a list without
checks. A TableView moves by cells instead, with `move_cursor`, `next_cell`, `page`, and `goto`, and
`table_view.activate()` acts on the cell under its cursor. A view off the focus
route, such as a preview beside a list, is moved by an application command that
calls `scroll_node`.

Some commands take the index of an item, counted from 0, and need no selection:

- `dropdown.choose(index)` chooses an item, with the popup open or closed.
  `dropdown.open()` opens the popup, which moves its selection by keys of its
  own, and `dropdown.cancel()` closes it. A dropdown without items disables
  `open`.
- `menu.activate(index)` activates a row of the open menu, and `menu.cancel()`
  closes the menu. `activate` is disabled for a row that does nothing, and while
  the menu is closed.
- `confirm.answer(index)` gives an answer of the open question, and
  `confirm.decline()` gives the one that declines. A question can ignore keys
  and clicks for a moment after it opens. That delay does not hold `answer`
  back, but `decline` is disabled until it ends.
- `tabs.select(index)` activates a tab. `tabs.cycle(delta)` moves by tabs from the
  active one, and wraps around at the ends.

Use `canopy.keymap` to write a keymap. The named fields of the table are the
fields that every entry shares: `mode`, `path`, `phase`, `tier`, and
`show_in_help`. The array part holds the entries. An entry has `key` (one key
spec or an array of key specs), `mouse` (one mouse spec or an array), a
`description`, and an `action`. An entry needs `key`, `mouse`, or both.

```luau
local fs = command.file_select

canopy.keymap({
    path = "preview",
    { key = "j", description = "Scroll down", action = fs.pan_preview("down") },
    { key = { "k", "Up" }, mouse = "ScrollUp", description = "Scroll up", action = fs.pan_preview("up") },
    { key = "esc", action = fs.exit_preview() },
})
```

Help shows the `description`. An entry without one takes the first sentence of
the command's documentation, without its period, or the registered text of the
intent. A function, a menu, and a command without documentation have no such
text, so their entries need a `description`.

`path` is one path filter or an array of path filters. With an array, each entry
binds its inputs at each path:

```luau
canopy.keymap({
    path = { "**/log/", "**/search_bar/**/" },
    { key = "n", description = "Next match", action = command.log.search_next(1) },
    { key = "N", description = "Previous match", action = command.log.search_next(-1) },
})
```

Set `show_in_help = false` to omit a binding from shortcut help and menu hints.
It defaults to `true`. A keymap entry can override its keymap's value. The
binding still runs and appears in `canopy.bindings()` and
`canopy.available_bindings()` with its `show_in_help` value.

`canopy.bind` takes one table with the fields of an entry and the shared fields.
It acts as a keymap with one entry:

```luau
canopy.bind({
    key = "Ctrl+g",
    tier = "global",
    phase = "before_widget",
    description = "Show key bindings",
    show_in_help = false,
    action = command.root.toggle_help(),
})
```

Both calls validate every field and entry before they install a binding, and a
call with an error installs nothing. An unknown field, an entry with neither
`key` nor `mouse`, a spec or a path that does not parse, an empty array, a path
listed twice, and an input bound twice are errors. The bindings install in the
order of the entries, then of the paths, and then of the inputs, keys before
mouse specs. A later binding wins a precedence tie. The call returns the binding
ids in the same order. Every binding records the call site as its source.

The optional `path` field limits a binding to matching route paths. The optional
`mode` field puts a binding in a named mode. Set `tier = "global"` for a global
binding, which cannot also name a mode. The path of a global binding must be
anchored at both ends. A global binding without a path takes `/**/`, which
matches every route.

`Ctrl+g` is Canopy's standard help key. A control chord reaches its binding
even while a text field has focus, where `?` is a character to insert.

In help, `/` opens a search over every key that the focus reaches, also the
keys inside its menus and the menus that they open. Matching is fuzzy and
ignores case. Each result shows the chain of keys that reaches it, such as
`p h`, and the menus on that chain, such as `Go to › home`. Enter keeps the
results and returns the keys to the list. Esc clears the search, and the next
Esc closes help.

`F1` opens the command palette, which `root.default_bindings()` binds after the
widget, so an embedded terminal keeps the key. Another key can run
`command.root.toggle_palette()`. The palette lists the commands that can run from
the focus:

- First come the commands that a key runs, also inside a menu and also with
  `show_in_help = false`. Such a row shows the chain of keys and the words of
  help. Keys that run one command on one node with the same words share a row,
  such as `n, space`, which runs the call of the first key. A binding that runs
  a function is not listed.
- Then come the other commands that have a `label`, need no argument, and return
  nothing, by `group` and `label`. A command without a label shows only while a
  key runs it.

A disabled command, a command marked `hidden`, and a command that needs the event
that ran it are not listed. Typed text searches the words and the groups, and
selects the best match. Up, Down, Page Up, and Page Down move the selection. Enter
closes the palette and runs the selected command, with the focus back where it
was, and Esc only closes it.

### Key scope

Keys that belong to one pane follow focus. Put focus in the pane, and scope its
keys with `path`. The keys then apply while focus is on or inside the pane, and
help follows focus without further work. Use a mode only for a state that no
widget holds, such as a menu or an input mode that the script alone controls.
Do not copy widget state into a mode: when the widget changes that state, the
mode stays behind.

A path filter is a list of node names separated by `/`. A segment matches one
node name, `*` matches any one name, and `**` matches any number of names. A
leading `/` anchors the filter at the root, and a trailing `/` anchors it at the
end of the path. Without anchors, the filter can match anywhere in the path.
Routing checks the filter against the path of each node on the route, from the
focus up to the root.

The trailing anchor changes the scope. A filter such as `preview` matches the
path of every node in the `preview` region. At the focused node, it therefore
wins over an unfiltered binding of the same tier. A filter such as `preview/`
matches only at the region's own node. When focus is on a descendant, an
unfiltered binding wins there first.

An `after_widget` binding runs only when the focused widget declines the key.
For example, an `Input` declines Up, Down, PageUp, PageDown, and control chords,
so the path keys of its region still see them.

### Modes and menus

`canopy.enter_mode(mode)` makes a mode the newest active mode. A mode that is
already active moves to the top, so one name appears in the stack only once.
`canopy.leave_mode(mode)` removes a mode wherever it is in the stack, and
leaving a mode that is not active changes nothing. `canopy.mode()` returns the
newest active mode, or nil when no mode is active, and
`canopy.active_modes()` returns every active mode, newest first. A key that the
newest mode does not bind falls through to the older modes and then to the
default tier. No call clears every mode, so a script changes only the modes it
names. Rust uses the same words: `Canopy::mode`, `enter_mode`, `leave_mode`,
and `active_modes`.

A widget enters and leaves modes through `Context::enter_mode` and
`Context::leave_mode`, so a key can have a meaning only while the widget is in
some state. The widget then holds the mode, and the mode is active only while
the widget is on the focus path. Its leave drops only its own hold, so two
widgets can hold one mode, and the mode stays while either holds it. A removed
widget drops its holds. A script, and a call from the root's context, hold for
the root, which holds a mode everywhere. A held mode that is not active still
keeps its name from a menu.

A menu is a mode that takes only the next key: it offers a choice of keys. Bind
the key that opens one to `canopy.menu(mode)`:

```luau
canopy.keymap({
    { key = "p", description = "Pane commands", action = canopy.menu("panes") },
})

canopy.keymap({
    mode = "panes",
    { key = "a", description = "Fit columns", action = command.file_select.autosize() },
})
```

The next key closes a menu. When the menu binds that key, the binding runs after
the menu closes, so it can enter a mode or open another menu. It runs before the
focused widget sees the key, whatever its phase. Any other key only closes the
menu, and does not fall through to older modes or to the default tier. Global
bindings still apply, and they also reach through every modal. `Root` lists the
keys of a menu in a small panel until the menu closes, centred over the
application and dimming it as a modal does.

An open menu is always the newest mode. `canopy.enter_mode` while a menu waits
for its key enters the mode under the menu: the menu still takes the next key,
and the mode is the newest once the menu closes. `canopy.enter_mode` and
`canopy.leave_mode` with the menu's own name are errors.
A mouse binding cannot open another menu while one waits for its key.
Opening a menu whose name is a held mode is an error, and the key that opens
it reports the error as a notice. An empty name is an error for all three
calls. A call that fails changes nothing, and mode hooks run only when the
stack changes.

A menu binding's action kind is `menu`, so help and the mode panel mark it
with `...` after its description: a key that leads to another choice reads
apart from a key that acts, and a description never spells the marker itself.
`canopy.bindings()` reports a menu with `action = "menu"` and the mode it opens
in `menu`. The binding records of `canopy.available_bindings()` have the same
field, and the `menu` of the snapshot itself is the menu that is open now.

`canopy.menu_bindings(menu)` returns the keys that a menu would offer from the
focus if it opened now, as its panel would list them. A menu that could not
open now, because the open modal suspends menus or the name is a held mode,
offers none. Help search reads each menu this way.

Native Rust installs bindings during setup with `Setup::bind(input, options,
target)`. The target is a `BindingAction`: a command call built by a generated
`call_<command>` function, such as `Root::call_toggle_help()`, a registered
intent, or a menu that names the mode it opens. The tier in the options decides
the semantics: a framework tier is registered idempotently for the group it
names, and an application tier replaces any binding with the same tier, input,
and path. `Setup::keys(group, path)` installs a table of framework keys that
share a group and a path. A `CommandCall` holds the command id, its arguments,
and an optional target. `CommandCall::with_target` sets exact, relative, or focus targeting, and a
Button or a native binding keeps it with the stored call. A call without a
target resolves from its origin: the dispatching node, or the node where a
binding wins.

Set `phase = "before_widget"` to run before widget input, or `phase =
"after_widget"` to run after the widget ignores input. Key and mouse bindings
take either phase. The default phase is `after_widget`. Explicit phases do
not change tier, specificity, or insertion ordering.

The registry keeps one flat record format for application and framework
bindings. `canopy.bindings()` returns all records, including normalized input,
tier, path, description, source, target kind, and phase. The `tier` field is
`framework`, `global`, `mode`, or `default`, in resolution order. A mode record
also names its `mode`, and a framework record names its framework `group`. A
record that runs a command holds it in `command`: its `id`, such as
`list::select_by`, its `arguments`, and its `target`.
`canopy.available_bindings(node?)` returns an owned snapshot of the effective
bindings for the specified node or current focus. The snapshot contains the
focus path, active modes, the open `menu`, the first `framework_group` that the
open modal admits, one winning record per key in `bindings`, and one winning record
per mouse input in `mouse_bindings`. Each winner includes its route path and
phase, and one that runs a command has the same `command`, with the current
`availability` of the command beside it. Contextual help and automation use this
same resolver as input routing. `framework_group` is absent without a modal, and
also in a modal that admits no group, such as a `Prompt`, or a modal of the
application that takes only its own bindings. The focus path tells the two apart.

A snapshot says what the named context would do with an input, not what the
next event will do. The mouse route starts at the requested node, as a click on
it would, and the pointer's own position plays no part: hit testing and mouse
capture choose the real target. Key discovery asks each widget along the route
whether it accepts the key, as routing does. An accepted key hides the
`after_widget` bindings it shadows, and a declined key lets the route continue.
The key list is exact for the current state.

`canopy.explain_key(key, node?)` analyzes one key without sending it. The record
names the focus and path, and one step per examined node. A step has `accepts`,
which says whether the widget accepts the key, and an optional `binding` record
with the selected binding's `id`, `action`, and `phase`. The `outcome` has a
`kind`: `binding`, `menu`, `widget`, `menu_dismiss`, or `unhandled`. A
`binding` or `menu` outcome names the winning `binding`, its `node` and
`path`, its `action` (`script`, `command`, `intent`, or `menu`), and its
`phase`. A `widget` outcome names the consuming `node` and `path`. The
explanation is advisory: the state can change before the key arrives.

`canopy.key_for(action)` returns the label of a key that reaches a
`CommandCall` or a registered intent name from the current focus, such as
`"ctrl+g"`, or nil when no key does. An unregistered name is an error. Messages
and hints use it to name keys that follow the bindings rather than repeating
them.

`canopy.route_trace()` reports what routing actually did. Each entry has a
`kind`: `start`, `before_widget_binding`, `offer_intent`, `widget`,
`after_widget_binding`, `run_binding`, `default_action`, `bubble`, `handled`,
`unhandled`, or `notice`. An intent offer traces as `offer_intent`. A
`notice` entry ends a route whose binding or widget handler failed, and its
detail is the notice's message.

`canopy.send_key_checked(key, expectation)` sends a key only when its analyzed
route matches. An expectation is `{ kind = "widget", node = ... }`,
`{ kind = "binding", binding = ... }`,
`{ kind = "menu", binding = ... }`, `{ kind = "menu_dismiss" }`, or
`{ kind = "unhandled" }`. A detached node or a mismatched outcome is rejected
before delivery. During delivery a guard compares each step and stops before
an unexpected widget or binding gets the key.

An `input` field is the spec a binding is written in, such as `Ctrl+LeftDown`
or `ScrollUp`, so a reported label parses back to the record it names.

`canopy.unbind(ids)` removes the bindings of one id, or of the array that
`canopy.bind` and `canopy.keymap` return. The id of a framework binding is an
error, and then the call removes nothing. `canopy.unbind_key(key, selector?)`
and `canopy.unbind_mouse(mouse, selector?)` remove the application bindings of
one input. Each of the three returns the number of bindings that it removed, and
0 is no error.

Without a `mode`, a selector matches the bindings outside every mode, in the
global and the default tier. The key `d` of a menu is another key to a user than
`d` alone, so `canopy.unbind_key("d")` keeps it. With `mode`, a selector matches
that mode only. `tier` is `"global"` or `"default"`, and excludes `mode`. `path`
is the exact text of a path filter, as `canopy.bindings()` reports it, and `""`
matches the bindings without one:

```luau
canopy.unbind_key("d", { path = "**/log/" })
canopy.unbind_key("d", { mode = "copy" })
```

`canopy.clear_bindings()` removes every application binding and clears the mode
stack. Scripts cannot remove or replace a framework binding, but they can move
one to another key.

Registered widget default bindings appear as `owner.default_bindings()` in the
generated API. Calling that helper installs the Rust-registered default binding
script for that owner. The inline widgets register these scripts:

| Script | Keys |
| --- | --- |
| `button.default_bindings()` | Enter, Space, and a click activate the button |
| `selector.default_bindings()` | Enter and Space choose the selected item |
| `dropdown.default_bindings()` | Enter and Space show the items |
| `tabs.default_bindings()` | Ctrl+Page Down and Ctrl+Page Up go to the next and the previous tab |
| `columns.default_bindings()` | Tab and Shift+Tab go to the next and the previous pane |
| `diff_view.default_bindings()` | `]` and `[` go to the next and the previous change |
| `table_reader.default_bindings()` | `i` starts or ends the selection of a cell, `L` and `H` move over the columns |
| `table_view.default_bindings()` | The keys that select, copy, and move within a row, and Enter, which opens a cell if the host acts on cells |

Each script binds under the name of its widget, such as `**/tabs/**/`, so a
widget that its host mounts under another name does not get the keys. The scripts
leave out the navigation keys, so a host also calls `nav.default_bindings()`.
Only `button.default_bindings()` is part of `root.default_bindings()`.

Where two of these paths match the same node with the same key, the later call
wins. Call the script of an inner widget after that of the widget around it. For
example, a table in a column keeps its Tab when `table_view.default_bindings()`
runs after `columns.default_bindings()`.

### Moving keys

`canopy.rebind(from, to, selector?)` moves the bindings of the key `from` to
another key, or to each key of an array, and returns the new binding ids. An
array that contains the old key keeps it, so a binding can get a second key:

```luau
canopy.rebind("d", "x")
canopy.rebind("q", { "q", "ctrl-q" })
canopy.rebind("n", "]", { path = "**/log/" })
canopy.rebind("/", "f", { group = "picker" })
```

The selector works as in `canopy.unbind_key`. Without one, the call moves the
bindings of the key at every path, but not those of a mode. Mouse bindings do not
move.

A moved binding keeps its action, description, path, tier, phase, and help
visibility. Its source is the script that moved it, and its old id is dead. It
counts as the newest binding, so it wins a precedence tie.

These are errors, and an error moves nothing:

- No binding matches.
- `to` lists a key twice.
- Another binding of the same tier and path holds a key of `to`. The message
  names it. Unbind it or move it first. To swap two keys, move one of them to a
  spare key first.

A binding of a new key at another path is no error, because the more specific
path wins. Move a key after the call of `owner.default_bindings()` or
`canopy.default_config()` that binds it, because a later call binds the old key
again.

With `group`, the selector matches the keys of one framework group in place of
the application bindings. A framework group holds the keys of one kind of modal,
such as `picker`. `canopy.bindings()` reports the `group` of each framework
binding, and an unknown name is an error that lists the groups. `group` excludes
`mode` and `tier`. `canopy.clear_bindings()` leaves a moved framework key where
it is.

Escape is the way out of a modal. With `group`, it therefore stays where it is,
and no other key moves onto it:

| Call | Result |
| --- | --- |
| `canopy.rebind("Escape", { "Escape", "q" }, { group = "picker" })` | Escape and `q` both close a picker. |
| `canopy.rebind("Escape", "F10", { group = "picker" })` | An error: Escape must stay. |
| `canopy.rebind("/", "Escape", { group = "picker" })` | An error: Escape has its own action. |

A move acts from the next key on, also while a modal or a menu is open. A
function can move its own key as it runs.

A key that a widget reads itself is not a binding, so it does not move. Examples
are Enter and Escape in a `Prompt`, Escape and the text keys in an open filter,
the letters of answers, of menu rows, and of the rows of the options panel, and
the vi keys of an editor.

## Persistent Modules

`CanopyBuilder` makes setup order explicit. Its owned `configure` callbacks
receive a `Setup` handle. `Setup` holds every registration that the API fixes
when it finalizes: commands, default bindings, framework and application
bindings, intents, the default configuration, startup scripts, fixtures, mode
hooks, render limits, and the initial styles. A type registers what it needs in its `Register` impl.
Named `bindings` and `config` sources run after finalization, in insertion
order. Owned `assemble` callbacks then create the widget tree on the finalized
`Canopy`. `build()` consumes the builder and returns no application on failure.
Native and database effects are not rolled back; retry with a fresh builder and
suitable application resources.

Build does not prepare a frame or run startup. The first runtime preparation
runs startup, calculates geometry, then invokes `on_start` before publication.
`CanopyBuilder` is the only way to construct an application, and the only way
to register. Nothing registers after finalization.

Builder user and project script roots default to disabled. Register each root
with `user_script_root(path, ScriptTrust::TrustedLocal)` or
`project_script_root(path, ScriptTrust::TrustedLocal)` to enable it. A root
declared `ScriptTrust::Disabled` is not mounted, inspected, required, or executed.
An explicit `script_file(path)` call selects that local file for execution.

Trusted scripts can exercise the application's exposed native actions,
including filesystem and database effects. VM limits bound script execution;
they do not restrict the authority of those native actions. Explicit MCP launch
modes opt into trusted-local automation. A trusted socket requires an appropriate directory and host
filesystem permissions. Raw `serve_uds` is an explicitly trusted low-level API.

Canopy can mount existing user and project directories at `@user` and
`@project`. The roots are validated when the API is finalized. Scripts may use
explicit-root imports such as `require("@user/keymap")` and relative imports
within the current mount. Parent traversal, unknown mounts, ambiguous reverse
mappings, and symlink escapes are rejected.

Rooted config and startup files keep one source identity through typechecking,
compilation, loading, diagnostics, and tracebacks. `init.luau` maps to its
mount root (`@user` or `@project`), matching directory-module resolution.

## Startup Scripts

Startup scripts run once, after the app finalizes its script API. The layer
order is: app scripts registered with `Setup::register_startup_script`, then
`@user/init.luau`, then `@project/init.luau`.

Every startup root must define:

```luau
function setup()
end
```

Canopy typechecks startup roots against an obligated surface before execution.
Missing or mismatched obligations fail startup with a diagnostic naming the
global and required type.

Keep top level startup code to imports, locals, and pure construction. Put side
effects such as bindings, mode setup, and command calls inside `setup()`.
Required modules loaded by startup scripts keep the ordinary paired `.d.luau`
conformance contract; they do not need their own `setup`.

A startup script that fails leaves the bindings of every tier and the modes as
they were before it ran. The `on_start` callbacks that it registered and that
still wait are released. Those from before it that still wait are kept, in their
order. A callback that already ran, in a frame that the script prepared, stays
run. The other effects of the script stay too.

### Default configuration

An application registers its default configuration with
`Setup::register_default_config(source)`. The source defines `setup()`, as a
startup script does, and an error in it fails the build. Registration runs
nothing. A script runs the defaults with `canopy.default_config()`, so the
configuration of a user is a layer over them:

```luau
function setup()
    canopy.default_config()
    canopy.rebind("d", "x")
end
```

Call `canopy.default_config()` first. It binds every default key again, so a
second call puts back a key that the script moved or replaced. An error in the
defaults fails the script that runs them. The call is an error in an application
that registers no default configuration, and in the default configuration itself.
The journal records each run as `startup:default_config`.

`CanopyBuilder::user_config(home, defaults)`, from `canopy_mcp::UserConfig`,
registers `defaults`. Then it mounts `home` as `@user` when that directory holds
`init.luau`, and otherwise registers a startup script that only runs the defaults.
A user file that never calls `canopy.default_config()` gets no default key.

`ConfigHome::write_stub(print_defaults)` writes a first `init.luau`, unless one
exists. The argument is the command that prints the defaults. For an application
that takes the shared launch arguments, `Launch::write_stub(app)` writes the file
on an interactive run with a home. A failure is a warning there, because a run
without the file acts the same. This is the file for `fh`:

```luau
-- Your configuration, which runs as the application starts.
-- canopy.default_config() binds the default keys. This command prints them:
--     fh --default-config

function setup()
    canopy.default_config()
    -- Put your changes after it. For example, move a key, give a key a second
    -- one, or change a key of the pickers:
    -- canopy.rebind("d", "x")
    -- canopy.rebind("q", { "q", "ctrl-q" })
    -- canopy.rebind("/", "f", { group = "picker" })
end
```

## Fixtures

Fixtures are named setup functions registered by Rust code. Automation tooling
can apply a fixture before evaluation. The generated `.d.luau` file lists
fixture names and descriptions as comments, and `canopy.fixtures()` returns them at
runtime.

Headless MCP evaluation supports `fixture`. A live app refuses it, so a caller
that connects to its socket must use the fixture tool before evaluating a
script. `canopyctl` does this for a live eval that names a fixture.

`canopy.apply_fixture(name)` applies a fixture to the running app from a script,
as the fixture tool does. The script goes on after it, also when the fixture
replaces the root. Node handles from before the call may be stale after it. An
unknown name is an error that lists the names. A fixture that evaluates a script
fails there with `script_busy`, and what it did stays.

## Diagnostics

`canopy.log(value)` appends a log line to the evaluation result.

`canopy.notices()` returns the notice log, oldest first: the newest 100
notices of every level. Each `Notice` record has an `id`, a `message`, a
`level` of `info`, `warning`, or `error`, a `repeats` count, and `live`, which
is true while its toast shows. An error that the application reported and
survived also has the failure's `kind` as script error payloads report it
(`command_exec` for a failed command, `app` for an application error,
`invalid` for a refused request), a `source` of `binding`, `widget`, or `poll`,
and the `node` when known. A binding's command or callback, a widget's key,
event, or intent handler, or a widget's poll can fail this way. A key a script
sends is input, so a failure it causes is a notice rather than a script error:

```luau
canopy.send_key("d")
local notices = canopy.notices()
canopy.assert(notices[#notices].message:find("trash failed") ~= nil)
```

A script call is not input, so an owner function and `canopy.run` still raise a
failing command's error in the script. An error of the kind `internal` reports a
fault in canopy or in a widget, not in the script. If a function bound to a key
raises one, the run ends. A timeout, a cancellation, and a script that finds the
runtime busy end it too. Any other error of such a function becomes a notice.

`canopy.notify(message, options?)` posts a notice. `options.level` is `info`
(the default), `warning`, or `error`, and `options.duration` is the number of
seconds a toast shows. Without one, the level sets it: two seconds for info,
four for a warning, and six for an error. A configuration function can report its
own outcome this way, and a script can read what a key reported after its
toast has gone:

```luau
canopy.send_key("h")
local notices = canopy.notices()
canopy.assert(notices[#notices].message == "top of repo")
```

`canopy.desktop_log()` returns what the application copied and opened, oldest
first, in a run that draws on no person's terminal: a `copied` list of texts and
an `opened` list of URLs. Such a run leaves the clipboard and the browser alone.
An image appears as `image WxH` and a file as `file`. The log omits the
local file path. Each list keeps its newest 100 entries. In a
person's terminal both lists stay empty, because the calls reach the desktop.

`canopy.assert(condition, message?)` records an assertion result. A failed
assertion also fails the script.

`canopy.shot(id, options?)` prepares pending changes, then records a capture of
the published frame in the output of the evaluation, with an optional `title`
and `caption`. A script that fails keeps the shots that it took. A shot of a
binding belongs to the evaluation that sent its key. An evaluation holds at most
256 shots, and one more is an error. So is a shot outside an evaluation, such as
in a startup script or a key of a person: no report would return it. The
[gallery](agent-loop.md#gallery) draws the shots of its scripts.

MCP evaluation returns:

- `success`
- `state`
- `value`
- `logs`
- `assertions`
- `shots`, when the script took one
- `diagnostics`
- `timing`
- `error`

`state` is `completed`, `failed`, `timed_out`, or `cancelled`.

## Sending Input

A script sends input by the route that a terminal's input takes, so bindings,
modes, and widgets handle it alike. `canopy.send_key(key)` sends one key, and
`canopy.send_text(text)` types a text: one key for each character, a line break
as Enter, and a tab as Tab. An error stops the text, and the keys before it stay
sent. `canopy.send_paste(text)` sends a text as one paste, as a terminal does.

```luau
canopy.send_key("a")
canopy.send_text("Buy milk\n")
```

`canopy.send_mouse(spec, at)` sends one mouse input. The spec is one that a
binding takes, such as `LeftDown`, `ctrl-LeftDown`, `MiddleDrag`, `Moved`, or
`ScrollUp`. `canopy.send_click(at)` presses the left button and releases it, and
`canopy.send_drag(from, to)` presses at one place, then drags to another and
releases there.

A place is a `ScreenTarget`, one of:

- A `Point`, which is one screen cell.
- A `Rect`, which is the middle cell of its part on the screen.
- A node, which is the middle cell of the part of its content rectangle that
  shows. Each ancestor cuts that part, as it cuts what the node draws.

A rectangle or a node with no cell that shows is an error, which says whether it
is empty, hidden, detached, or off the screen. Each call prepares pending
changes and reads its places once. A click whose press moves the node still
releases at the pressed cell.

`canopy.find_text` returns a `Rect`, so a script can click what it reads:

```luau
canopy.send_click(assert(canopy.find_text("Save")))
canopy.send_mouse("ScrollDown", assert(canopy.find_node("**/list")))
```

## Waiting for State

Use `canopy.wait_for(predicate, timeout_ms?)` for asynchronous state changes.
The predicate reads whatever the change shows, such as `canopy.target(owner)`
or `canopy.shows(text)`. The wait subscribes to snapshot publication, to
turns that dispatch input, and to optional deadlines. It rechecks before
parking to avoid a lost wake. The runtime services
input and automation between resumed segments. A wait does not run its own
event loop or recursively service automation.

A wait that times out, by its own limit or by that of the evaluation, is an
error of the kind `timeout`. Its message names the line of the call after the
name of the source, and the lines of up to seven calls that led to it. The
source of an evaluation is `canopy`. An error that the predicate raises passes
through the wait as it is, with its kind and the line that raised it.

A host that drives the app through a terminal synchronizes with two calls.
`canopy.input_count()` returns how many input events turns have dispatched
from their input, such as a terminal's; keys a script sends do not count.
`canopy.terminal_apc(payload)` queues an APC string, `ESC _ payload ESC \`,
to follow this turn's frame on the terminal, and returns whether a terminal
will receive it. Headless, it queues nothing and returns false.

Screen observation reads published cells. Refreshing a snapshot does not advance
the backend's output baseline. A later visible frame still includes those changes.

## Typechecking

`Canopy::check_script(source_name, source)` checks Luau source against the
finalized canopy API using the ruau type checker and returns a
`ScriptCheckResult`. The source name appears in the diagnostics. Checking is
available unconditionally on every build target.

Diagnostics use `error` or `warning` severities and carry a source name when
Ruau associates them with a named source. Error diagnostics fail MCP evaluation
before execution. MCP evaluation reports `ScriptCheckDiagnostic` unchanged, so
the `source` field travels with each diagnostic in the `diagnostics` array.

After API finalization, every compile typechecks the source against the
finalized surface in every build. Error diagnostics fail compilation with a
parse error. Scripts compiled before finalization are only syntax-checked.

## The VM, sandboxing, and limits

Scripts run on the ruau Luau VM, a pure-Rust implementation. The VM is built
once at API finalization from a validated surface: the base module plus
per-owner command declarations are audited against the host functions actually
registered, so the typed surface and the runtime surface cannot drift apart.
The VM is sandboxed: globals are frozen, and each compiled script runs in its
own chunk environment, so global writes in one script are not visible to
another. Runtime compilation (`loadstring`) is not available. `require` is
available only through configured module sources such as the persistent roots
above.

Every script invocation runs under resource ceilings: a gas (instruction)
budget bounds runaway loops even without an explicit timeout, and a memory cap
bounds script allocations. Exhausting either fails the script with a runtime
error.

`print(...)` output lands in the evaluation log alongside `canopy.log`, bounded
by a per-invocation quota; output past the quota is dropped with a truncation
marker. Script-declared key and mouse bindings record their declaration site
(`script:LINE`) as the source visible through `canopy.bindings()`.

## Timeouts

The driver includes parked time in each evaluation deadline. VM limits also check
running Luau at safepoints. Expiration surfaces as a structured `ScriptTimeout`
error. Explicit cancellation produces `ScriptCancelled` and MCP state `cancelled`.
MCP clients that cancel a request do not receive a late response for that request.

Timeouts do not kill a thread or process. Rust callbacks must return to Luau
before the cancellation can be observed. A long native callback can therefore
run past the requested timeout. Infinite Luau loops time out with `state =
"timed_out"` and `error.type = "timeout"`.
Construction, typechecking, startup, and rendering remain synchronous. Transport
cancellation cannot interrupt these phases. VM instruction quanta and a scheduler
yield between headless turns let cancellation interrupt busy Luau evaluation
without disabling Tokio's cooperative budget.

## Testing

Use `canopy.snapshot()` to read one completed frame. It returns detached records
for cells, focus, and every live arena node, including detached nodes. Reading a
snapshot runs no hooks and does not advance its `frame_id`. It returns `nil`
until a first frame has been prepared. A headless evaluation prepares its initial
frame before running user source.

After commands return, call `canopy.prepare()` to publish pending changes. Calls
made while a native widget mutation callback holds its widget fail with
`InvalidPhase`. Old snapshots retain their values after later publications and
node removal; their node tokens do not become durable references.

Node snapshots distinguish `attached`, `displayed`, and `intersects_viewport`.
Displayed nodes have no hidden ancestor. Offscreen displayed
nodes retain their computed rectangles; non-displayed nodes have no current
screen rectangle. Intersection includes ancestor clipping but makes no claim
about occlusion.

The `semantics` of a node hold what its widget declares: a role, a label, a
value, the keys of the selected and the checked items, and the status of its
action. Each stock control declares them, as the table in
[Semantic values](./styles.md#semantic-values) lists. Use them to find a control
and to read its state. The text of an Editor and a sensitive input value are
never there. A snapshot also holds the controls that do not show, such as a
closed picker with its last items, so check `displayed`:

```luau
canopy.prepare()
for _, node in assert(canopy.snapshot()).nodes do
    if node.displayed and node.semantics.role == "picker" then
        canopy.assert(node.semantics.label == "Bookmarks")
        canopy.assert(node.semantics.selected_keys[1] == "/tmp")
    end
end
```

`canopy.screen_text(within?)` prepares pending changes, then returns the
published frame's text, one line per row. `within` crops it to a `Rect` of the
screen, or to the part of a node's content rectangle that shows.
`canopy.snapshot().cells` holds the styled cells. Use a snapshot for
attachment, ancestor visibility, and clipping decisions.

A snapshot's `frame_mode` is `glyphs`, `gutters`, or `precise`. Its `borders`
array describes the resolved edges separately from text and image IDs.
A run starts at screen cell `x`, `y`, counted from zero. It covers `len` cells
to the right or, when `vertical` is true, down. Runs never overlap.
Every cell of a run carries the same `junction`.

The junction’s `arms` field adds 256 for left, 512 for right, 1024 for
top and 2048 for bottom. Its `x` and `y` locate the intersection from
the left and top in 256ths of the travel available to the stroke.
`width` and `radius` use 256ths of a column width on both axes. Zero
radius gives a square join. The pattern is in `style`. The center takes
`color`. Optional `left`, `right`, `top` and `bottom` colors override it
on individual arms.

The optional `nw`, `ne`, `se` and `sw` fills cover the corresponding
regions above text and images. A missing fill preserves the backdrop.
An optional `gap` paints one stroke width beside the line in preserved
regions. A letter partially visible behind a dialog is still a complete
grapheme in `screen_text()`. Inspect its rule to tell which part shows.

Use `node.semantics.frames` to inspect each pane. The `outer`, `content`,
`header`, `footer`, `vertical`, and `horizontal` rectangles are relative to the
top left of `node.rect`. Absent bands and tracks have empty rectangles.
The pane's `mode` accounts for local glyph fallback. The `target` identifies
the enclosed node, if any. The four strings `header_start`, `header_end`,
`footer_start`, and `footer_end` retain the full captions before truncation.

Use `node.tracks` to find the visible scrollbar intervals and their `target`
nodes. Each track reports `start`, `len`, `thumb_start`, and `thumb_len` in
screen cells along its `axis`. The exposed interval `[exposed_start, exposed_end)`
uses half cells from the top or left of the screen. Occlusion can split one
track into several intervals.

To explain a frame cell, use its zero-based screen coordinates. A request
schedules a paint, even in an idle app. Read the result before changing
the scene.

```lua
local host = canopy.frame_session()
local id = canopy.trace_frame_cell(10, 0)
canopy.prepare()
local cell = canopy.frame_cell(id)
if cell.status == "ready" then
    return {host.mode, cell.frame_id, cell.content, cell.omissions}
end
return cell.status
```

`frame_session()` gives the last probe, pitch source, input units and
available features. `fallback` distinguishes a request for glyphs, a
startup override, an incomplete reply, a missing feature or an unusable
pitch. A resize can refresh the pitch while retaining graphics support.
Headless reports mark simulated capabilities.

Only one request is current. It stays `pending` until publication.
Invalidation, a later frame or another request makes it `stale`.
Reading never triggers a paint. The ready record includes the effective
mode, snapped bands, gap, panel, bar, stem and hit target. A widget can
use glyphs within a native session.

This record describes Canopy's intended output. To check reception, read
the [terminal's border runs](agent-loop.md) after the same frame.
Gallery runs set `audit_frames` on headless evaluations. Each capture
checks the final rules against the content, including wide text and
inline icons. A failure reports the cell, grid and pitch.

`canopy.find_text(text, within?)` prepares pending changes, then returns the
cells of the first match by rows from the top left as a `Rect`, or nil.
`canopy.shows(text, within?)` returns whether there is a match. A match is whole
cells of one row, and its case counts. `within` limits the search to a `Rect` or
to the part of a node that shows, so a hidden or detached node holds no text. An
empty text, or one with a line break, is an error.

`canopy.capture()` prepares pending changes, then returns the published frame
as styled text: its width and height, a list of distinct styles, and the runs
of text of each row. A run names its style by index, from 0, and counts the
cells it covers. The optional `borders` array uses the same runs as a snapshot.
A capture omits this field when the frame has no decorations.
Like a snapshot, a capture shows every cell at rest: an animation shows its
rest color, and a drifting gradient its rest position. `TermBuf::capture` makes the same
record in Rust, and `canopyctl gallery` draws the captures of `canopy.shot` as
PNG images.

`canopy.snapshot().cursors` holds the cursors the frame painted, the primary
cursor first. Each record has the declaring node, the screen location, the
role, the shape, the painted color, the motion, and whether it is primary.
Assert cursor roles and locations directly; do not infer them from cell colors.
Snapshots show every cell at rest, so moving colors never change what a script
reads.

`canopy.set_theme(theme)` switches to a stock theme by its name, such as
`dracula`. There is no read of the theme, because an application can set a
palette of its own, which has no name.
`canopy.set_cursor_look(role, look)` replaces parts of a cursor role's look in
every theme, for example `{ color = "#98c379", motion = "steady" }`, and
`canopy.cursor_look(role)` returns the look that the role has in the current
theme. `canopy.set_motion(options)` replaces the given motion settings:
`enabled`, `max_fps`, `idle_ms`, and `blink_ms`, and `canopy.motion()` returns
them. Both reads set every field. `canopy.set_motion` restores the settings that
`canopy.motion` returned. A cursor look has no such restore: a look that a script
sets back holds in every later theme too, and its motion has the default times.
`canopy.glyphs()` returns the block mosaic characters that the terminal draws
well, `full` by default or `blocks`, and `canopy.set_glyphs(glyphs)` sets them. Image
views, font banners, and big text choose their symbols from the setting, and a
change lays the frame out again.

The generated API is test-covered by an exact golden tail that includes command
enums, optional arguments, fixtures, and default bindings.

Script ABI tests cover command calls on each kind of target, optional
arguments, error reporting, logs, assertions, nested callbacks, deferred
release, unbind, and event dispatch.

## Versioned replay

`canopyctl eval --replay-out trace.json` writes a `canopy.replay/1` envelope
from the evaluation's actual metadata. Recording requires an API digest; a
failure before app construction still produces evaluation JSON, but cannot
produce a complete replay envelope.

```json
{
  "schema": "canopy.replay/1",
  "app": "todo",
  "api_digest": "recorded-api-digest",
  "execution": "fresh-app-per-eval",
  "screen": { "width": 120, "height": 40 },
  "fixture": "with_items",
  "reset": "isolated",
  "steps": [
    {
      "source": "todo.select_first(); todo.delete_item()",
      "expect": { "success": true }
    }
  ]
}
```

Replay checks application identity, API digest, execution mode, screen size,
and domain reset policy before applying a fixture or evaluating source. Headless
replay requests the recorded screen size. Live replay checks the current screen
and uses the explicitly selected socket. For example:

```sh
canopyctl replay trace.json -- todo mcp :memory:
canopyctl replay live-trace.json --socket /path/to/live.sock
```

Each `fresh-app-per-eval` step constructs a new app. Put a sequence that requires
shared state in one step's source. `live-session` steps share the running app;
reconnecting does not reset its widgets or database. Live replay applies a named
fixture once, before the first step that runs. Headless replay
passes the fixture into each evaluation. A missing fixture implementation is an
error in either mode.

`--allow-mismatch` reports each differing compatibility field before execution.
It does not permit an unsupported schema, malformed data, invalid dimensions,
or a missing fixture. A file database's `external` reset policy must not be
treated as `isolated` merely because headless evaluation creates a new UI.

Recorded failure steps are skipped unless `--include-failed` selects them.
Selected steps compare actual success with `expect.success`: an expected
failure passes when evaluation fails, and fails when evaluation succeeds.
`--fail-fast` stops at the first outcome that differs from its expectation.

Source strings are durable replay steps. Live node tokens and session IDs are
not durable node references; use identities and application identifiers.
