# Canopy Architecture

Canopy is a terminal UI runtime. `Core` owns the node arena, layout, focus, mouse
capture, commands, and input bindings. `Canopy` owns `Core`, the style map,
rendering, polling, scripting, and fixtures. Widgets own local state. They use
the context that a call passes to them; they do not keep arena references.

Treat this file as the current contract. If it disagrees with code, fix one before
adding behavior.

## Public API Surface

Application code imports core types from the crate root and domain types from
their module; it selects `canopy_widgets` types directly. Each item has one
canonical location, and there is no prelude.

The root holds the application, the widget, the contexts, and node handles:
`Canopy`, `CanopyBuilder`, `Setup`, `Register`, `Widget`, `Child`, `Mount`,
`Context`, `ViewContext`, `NodeId`, `TypedId`, `WidgetStamp`, `NodeName`,
`EventOutcome`, `ChangeOutcome`, `Delivery`, the `command` and
`derive_commands` macros, the `ScriptRecord` and `ScriptEnum` derives, `slot!`,
and `rgb!`. Everything else lives in the module that owns its concept:

| Module | Holds |
| --- | --- |
| `canopy::input` | Events (`Event`, `key`, `mouse`), `InputSpec`, bindings and their tiers, tables of framework keys (`KeyTable`), intents (`Intent`, `IntentName`, and the built-in `NavIntent`s), binding targets for key lookup (`BindingTarget`), modals and their framework groups, an owner's record of its modal (`ModalSession`), binding discovery, route analysis, and the route trace |
| `canopy::tree` | `ChildSlot`, `NodeIdentity`, `FocusDirection`, `FocusScope` |
| `canopy::layout` | Layout, `View`, scrolling (`ScrollOp`, `ScrollDirection`, `ScrollAxis`, `ScrollMark`), and `RevealAlign` |
| `canopy::render` | `Render` (including `Render::spans` and `Render::spans_over`), `RenderBackend`, `NopBackend`, `TermBuf`, `Cell`, `RenderLimits`, and `cursor` |
| `canopy::runtime` | `TurnInput`, `TurnOutcome`, `TurnError`, published frames (`FrameId`, `FrameSnapshot`, `NodeSnapshot`, `WidgetSemantics`), polls and wakes (`PollLifetime`, `NodeWakeHandle`), background work (`Watch`, `wake_channel`, `request_slot`), and notices |
| `canopy::script` | Evaluation (`EvalRequest`, `EvalTicket`, `EvalOutcome`), automation, the script journal, trust, and fixtures |
| `canopy::commands` | Command metadata, calls (`CommandCall`), typed callbacks (`Callback`), and arguments |
| `canopy::style` | Style maps, `PartialStyle`, colors, effects, shared part `roles`, and `themes` with its `Palette` |
| `canopy::desktop` | The clipboard and the browser: `Clip`, the `Desktop` service, and the `DesktopLog` |
| `canopy::text` | Styled text (`Span`, `SpanLine`), `width`, `cell_width`, truncation (`Truncate`), word wrapping (`wrap`, `wrap_with`, `WrapOptions`), grapheme slicing, and grapheme iteration (`graphemes`, `grapheme_indices`), which skips Unicode segmentation between ASCII characters |
| `canopy::geom`, `canopy::path`, `canopy::error` | Geometry, node paths, and errors |
| `canopy::terminal` | The Crossterm run loop |

`canopy_widgets` follows the same rule: every widget is exported at its crate
root once, and a module is public only when it carries a family of supporting
types: `chart`, `diff`, `editor`, `font`, `fuzzy`, `highlight`, `list`, `menu`,
`mosaic`, `paged`, `regex_search`, `rows`, `scrollbar`, `table`, `terminal`, and
`view_search`. `canopy_widgets::format` holds formats of values for
display: ages (`AgeFormat`, `AgeUnits`), counts (`count`, `grouped`), sizes
(`bytes`), durations (`duration`), and paths below a home directory (`Home`).
With `graphics`, `canopy_widgets::image` re-exports the `image` crate, so a
caller of the image views needs no dependency of its own. Glyph sets are
associated constants (`BoxGlyphs::ROUND`, `ScrollbarGlyphs::THIN`), and a widget that runs inside modals ships its
framework group as an associated constant (`Confirm::BINDINGS`).

A widget gets its context as `&dyn ViewContext` or `&mut dyn Context`. The
methods belong to these two types, not to the traits, so code calls them without
an import. `dyn Context` also has every method of `dyn ViewContext`. Only Canopy
implements the traits. A parameter of these methods that is one node takes a
`NodeId` or a `TypedId`.

The `testing` feature adds `canopy::testing`. A public signature names its
types by their public path, and a test fails when a capture in `api/` shows a
private `crate::core::` path.

An application runs in two phases. `CanopyBuilder::configure` passes a `Setup`
handle, which owns every registration: commands, bindings, intents, the default
configuration, startup scripts, fixtures, mode hooks, render limits, the starting
theme, and the style rules widgets derive from its palette.
Each type registers what it needs in a `Register` impl. The builder then
finalizes the API and returns a `Canopy`, which has no registration methods.

`Canopy` is the running application. It owns `Core` and the style map, and its
fields are private. Apps install root widgets with helpers such as
`Root::install`, switch themes at runtime through `Context::set_theme`, and use `Canopy` methods for scripting, fixtures, input
modes, rendering, and automation. The `testing` feature adds hooks that tests
need and the builder cannot express: a manual clock, the event receiver, script
module invalidation, the journal limit, and layout timing.

Lower-level runtime state is crate-private. `Core`, `inputmap`, and raw arena
mutation are not reachable from app code, and `script` and the backend modules
expose only what the stable surface above needs.

Path-oriented APIs use `Path`, `PathFilter`, and `NodeName`. Literal path
components must be valid node names. Raw script path strings are validated at the
Luau boundary before matching. A node takes the name of its widget type in snake
case, without type arguments, unless the widget overrides `Widget::name` or the
parent names the node. `NodeName::new` names a node by a literal. It panics on an
invalid name, which is a compile error in a `const`. `NodeName::convert` makes a
valid name from text that is known only at run time.

A parent can say two things about a child as it adds it. `Widget::named` gives
the node a name in place of the widget's own, and `Child::with_layer` puts a
style layer around the widget and its descendants. Both return a `Child`, as in
`context.add_child(page, Container::row().named("tiles"))`. Each method of
`Context` that adds a typed widget also takes a `Child`, and so do `Dialog::add`
and `Tabs::add_tab`. The name and the layer belong to the node, so it keeps them
when it is detached, attached again, wrapped, or hidden.

Two rules keep the surface small. `Canopy` holds the operations that cannot
live on a context or on `Setup`, and the facade that tests and tools drive an
application through, such as `turn`, `eval_script`, and `apply_fixture`. A
new context query or mutation replaces or
generalizes an existing one, in the node-addressed form: it takes the node it
acts on rather than acting on the calling node alone. The generated captures
in `api/` record the surface, and every public API change is reviewed as a
diff of those captures. One part is missing from them: the capture tool leaves
out the methods of `dyn Context` and `dyn ViewContext`, so review a change of
those in `crates/canopy/src/core/context.rs`.

`EvalTicket::completion` exposes `futures::channel::oneshot::Receiver`
directly. Evaluation completion is a single-consumer event with that receiver's
polling and cancellation semantics, so a wrapper would add surface without
changing the contract.

## Widget capabilities

`canopy-widgets` enables its complete bundle by default. Basic forms can set
`default-features = false`; Input, List, Root, Help, and Editor remain
available. Input and Editor share a crate-private text buffer; `editor`
re-exports from it only `Selection`, `TextPosition`, and `TextRange`, which the
methods of `Editor` take, and the functions that count a string in the same
positions. Every widget is exported at the crate root
once, and a module is public only when it carries a family of supporting
types: `chart`, `diff`, `editor`, `font`, `fuzzy`, `highlight`, `list`, `menu`,
`mosaic`, `paged`, `regex_search`, `rows`, `scrollbar`, `table`, `terminal`, and
`view_search`. Every widget measures
text with `canopy::text::width`, and tab-aware cells with
`canopy::text::cell_width`, so measurement and painting agree.

Editor, TableReader, DiffView, and the Markdown reader are `Searchable`, in
`canopy_widgets::view_search`. Each finds a `SearchQuery` in what it shows, so a
host passes the query and never the matches. `Keep` says what a search does to
the reader: `Keep::Nothing` goes to the first match in view, and `Keep::Place`
leaves the view and the current match where they are. A view remembers the place
of its current match when its content changes, so a host that loads a text again
runs the query again with `Keep::Place`. A `SearchTarget` names a searchable node
whatever its widget.

Editor and DiffView highlight through any `canopy_widgets::highlight::Highlighter` a
host supplies; neither needs a feature for that. `syntax` adds the built-in
Syntect-backed `SyntectHighlighter`, so only its dependencies and detection
tables are optional.

| Feature | Additional widgets and dependencies |
| --- | --- |
| `syntax` | `SyntectHighlighter` and its Syntect dependencies |
| `terminal-widget` | Terminal and `itty-core` |
| `graphics` | `ImageView` (crate-root re-export), fonts, `image`, and `fontdue` |
| `devtools` | Inspector and tracing subscriber support |

Without `devtools`, Root creates no Inspector nodes or Inspector commands.
Core scripting and the Crossterm adapter remain available in every profile.

## Paged data

`canopy_widgets::paged::Paged` controls a bounded window over a provider's data.
It preserves provider order: it never sorts items and requires no ordering
trait. Stable item keys identify selections and viewport anchors; opaque page
cursors identify boundaries. These can be different types. The total count is
optional, so a provider can serve pages without scanning the complete dataset.

The controller emits requests and accepts replies. The host owns I/O, scheduling,
and cancellation. Request tokens reject replies from another controller, an old
query, or superseded navigation. Errors retain the resident rows and selection;
empty pages with a continuation pause until the host requests a retry.

The window evicts whole pages to preserve provider cursors. A pinned selection
survives eviction, and providers can optionally support seeking to its key or
to the last page. Pending keyboard movement continues when the next page arrives.
User scrolling can supersede that movement without losing the selection.

Renderers consume anchor or reveal intents after publishing rows, and acknowledge
reveals after layout. This keeps viewport preservation separate from selection
visibility. The controller has no runtime or rendering dependency; dummy providers
test page boundaries, stale replies, and virtual million-item datasets. `fh` uses
it for its flat filesystem listing.

## Tree Model

`Core` stores `Node`s in a `NodeArena<Node>` over `SlotMap<RawNodeId, Node>`. The
wrapper keeps the raw slotmap key private, so apps cannot forge `NodeId`s. A
`NodeId` is valid only while its node remains in the arena. Removed IDs are
invalid for application code, scripts, bindings, and tests.

The root node always exists. It has no parent and anchors the attached tree. A
node is attached when its parent chain reaches the root without cycles. Detached
nodes may exist during assembly or reparenting. The runtime does not render,
hit-test, or focus them.

A node stores a parent, ordered children, slots, a widget cell, layout
and view caches, and mount and polling flags. Parent links, child lists, and keys
must agree: parents list their children, children point back, and keys point only
at direct children.

## Structural Edits

`Context::edit_structure` runs its closure immediately and returns the value of
the closure. If the closure returns an error, the runtime restores its
structural checkpoint. A failed nested edit restores its own checkpoint, even
when the enclosing edit handles the error.

The checkpoint captures every arena node, including detached nodes. It restores
node metadata, topology, slots, layout and view caches, and lifecycle flags.
It also restores root, focus, mouse capture, deferred focus repairs, exit
requests, and pending style changes.
Layout metadata includes the widget base layout and persistent override.

The checkpoint shares widget cells with the live arena. Widget-owned mutations
survive rollback. Binding registration and external effects, including database
writes, are also outside this guarantee. Callers must compensate those effects
or make them safe to repeat.

Rollback unwinds completed mounts in reverse order before restoring the checkpoint.
Cleanup hooks must be safe to repeat. A failed mount can run again on a later
attachment attempt with its previous widget mutations still present.

## Node Lifecycle

Nodes start detached. Attaching a subtree under an attached parent mounts its
unmounted nodes in pre-order.

Removing a subtree runs `pre_remove` in pre-order, runs `on_unmount` in
post-order, then deletes the nodes. Every `NodeId` in the subtree becomes invalid.

Replacing a subtree deletes descendants first, then replaces the target widget.
The node keeps its ID and resets mount and polling state. Its widget incarnation
changes, so old poll callbacks and wake handles cannot reach the replacement.

Detaching clears the parent link but preserves mounted widgets. Reattachment does
not repeat completed mount hooks. Layout caches refresh when the subtree returns.

Runtime-managed work declares `PollLifetime::Node` or `PollLifetime::Attachment`.
Node lifetime ends on widget replacement or removal. Attachment lifetime also ends
on detach. Reattachment starts a new attachment generation. An edit updates the
generations of the subtree it moves and no others. Hiding ends neither
lifetime. `Widget::poll_lifetime()` defaults to node lifetime, preserving detached
terminal polling. Attachment polling initializes again after reattachment.

Each successful `Widget::poll` result replaces its previous timer.
`Ok(Some(delay))` schedules another poll, with delays below one millisecond
rounded up to let the adapter sleep. `Ok(None)` cancels scheduled polling,
including when an early node wake triggered the callback. A poll that fails
with a notice keeps polling at the delay the last success requested; any other
failure ends the run. Explicit wakes remain immediate.

`Context::wake_handle(lifetime)` creates a `Send + Sync` `NodeWakeHandle` for the
current widget incarnation. Attachment handles require an attached owner.
`wake()` returns `Queued`, `Coalesced`, or `Expired` and requests one owner poll.
Producers keep results in their own bounded channels. The runtime coalesces wakes
per owner and stores no producer-result queue.

A widget can also poll when another node changes. `Context::observe_scroll(node)`
polls it soon after the scroll offset of the node changes. A layout also limits
the offset when the canvas gets smaller or the view gets larger. A widget tells
that from a scroll by the offset that it saw last: if `View::clamp_scroll` of the
new view turns the old offset into the new one, the layout accounts for the
change.
`Context::observe_layout(node)` polls it after a layout that changes the size of
the node's outer rectangle or content, and before the frame paints, so the frame
shows what the poll does with the size. Use it for work that depends on a width,
such as wrapping text, in place of a measurement in `Widget::render`. A move, a
scroll, and a change of the canvas do not count as a change of size. The first
layout after the call always counts. A hidden node has an empty size, and a
detached node has no layout. Each observation ends when either node is removed,
or when the widget that observes is replaced.

Structural success commits lifetime expiration and cancels obsolete polling.
Provisional registrations allow workers started by mount hooks to wake before
commit. Rollback removes provisional registrations and preserves valid earlier
wakes. Successful edits also retire modals whose owner or modal widget is
detached or replaced.

## Background Work and Wakes

A widget hands slow work to a thread and hears of its results through a wake,
never a timer. The thread holds a `NodeWakeHandle` or a type that holds one.
Each wake queues one poll of the widget, which reads the results in
`Widget::poll`. Choose the type by what the widget needs from the results:

- `Watch<T>` holds one value and its revision, for state where only the latest
  value matters, such as a loaded page or a status. `update` changes the value,
  advances the revision, and wakes each watcher after it releases the lock.
  `drain` changes the value with no new revision and no wake, so a reader can
  take part of it. A widget calls `watch(handle)` in `on_mount` and keeps the
  revision it returns. The value, the revision, and the watchers share one
  lock, so no update falls between that revision and the registration. In
  `poll`, `changed(&mut seen)` says whether the value moved. Clones share the
  value. A second `watch` from the same widget replaces its first handle, and
  expired handles go on the next `update` or `watch`.
- `wake_channel(handle, capacity)` is a bounded queue, for a stream of results
  that each matter, such as the batches of a search. Each send wakes the owner,
  and the owner drains the receiver.

The requests to a worker take one of two forms:

- `request_slot()` is a box that holds at most one request, for a worker where
  only the newest request matters, such as a page load that a new selection
  replaces. The widget keeps the `SlotSender`, and the worker thread loops on
  `SlotReceiver::recv`, which returns a `Job` with the request, its generation,
  and a `CancelToken`. `send` replaces a waiting request and cancels the
  running job. `cancel` drops the waiting request and cancels the running job
  with no new request. Each `send` and `cancel` advances the generation, so a
  result is current only while its job's generation equals
  `SlotSender::generation`. A worker that ignores its token still cannot
  publish a stale result. Dropping the last sender cancels the running job and
  makes `recv` return `None`, so the thread ends. Dropping the receiver makes
  each later `send` fail with `SlotClosed`. `CancelToken::flag` hands the flag
  to an API that takes an `Arc<AtomicBool>`.
- A queue of its own, such as a `std::sync::mpsc` channel, for a worker that
  must run each request, or that weighs several kinds of request against each
  other.

A worker often pairs the two sides: a request slot for its requests, and a
`Watch` or a `wake_channel` for its results.

## Invariants

`Core::validate_invariants()` checks invariants that do not mutate widgets. In
debug builds every layout pass ends with it, so any tree mutation that reaches
layout is checked in tests. Release builds skip it, because it walks the
ancestors of every node.
`Core` is crate-private, so only canopy's own tests call it directly.

It checks the root, widget cells, reciprocal links, duplicate children, cycles,
keys, focus, mouse capture, lifecycle flags, attachment generations, layout
caches, computed view caches, and the semantic-key index.

It does not run layout. Run layout before using screen coordinates.

## Widget Access

The runtime has three widget access modes.

Read access borrows a widget immutably. Layout refresh, measurement, canvas
calculation, cursor lookup, focus checks, and script node inspection use this
mode. Nested read access is allowed.

Render access borrows a widget mutably while holding only a shared `Core`
reference. This lets widgets render local cached state without mutating the tree.
It is separate from read access so render-only borrowing is visible in code.

Mutation callback access temporarily removes the widget from its node slot and
passes `&mut Core` to the callback. Event, mount, unmount, poll, command, and
test helper callbacks use this mode. Nested access to the same widget fails
instead of aliasing the widget.

`ViewContext::with_widget` is the typed read path. It borrows in place and
does not invalidate. `Context::with_widget_mut` takes the widget cell for a
mutation callback and invalidates layout. `Context::update` is the same call
for a setter, whose closure takes only the widget and cannot fail. All three
check the node's widget type at runtime and fail with `NodeTypeMismatch` for
another type. `with_widget_dyn` and `with_widget_dyn_mut` give the closure a
widget of any type.

All widget access failures include the operation, node ID, node path, and source
error. Cell take and restore are safe code through `WidgetCellGuard`. The only
`unsafe` in the runtime is the reentrant script bridge.

## Callback Mutation

Callback mutation is immediate. A widget callback can create, attach, detach,
hide, focus, capture, scroll, and dispatch during the callback. Later code in
the same callback observes the new state.

A callback cannot remove or replace the active callback subtree. Removing or
replacing the current node fails. Removing or replacing an ancestor that contains
the current node also fails. Canopy checks this before running lifecycle hooks,
so a rejected edit does not partially run `pre_remove` or `on_unmount`.

Removing or replacing siblings is allowed. Removing the mouse-capture node
clears capture immediately. Removed `NodeId`s become invalid immediately.

Focus repair after an edit inside a callback waits until the outermost callback
returns every widget cell. A widget whose cell a callback holds cannot answer
`accept_focus`, so an immediate repair would skip it, and often that widget is
the one that should take focus back. When the edit takes the focused node out of
the tree, focus clears at once and the edit records its recovery candidates.
Once the cells return, recovery picks among them, unless the callback focused
another node in the meantime. Focus that stays in the tree on a node that can
no longer hold it moves only when the cells return.

Use `Context::remove_after_dispatch(node)` when an active callback must remove
itself or an ancestor. The bounded FIFO records widget incarnations and drains
after successful outer dispatch, once active widget cells are restored. Admission
fails when the batch reaches capacity. A failed nested dispatch discards requests
added since its checkpoint. A failed outer dispatch discards its remaining batch.

Missing or replaced targets are harmless. A lifecycle veto stops the drain and
discards its tail. Earlier successful removals remain committed. Direct removal
retains the restrictions above.

## Posting

A widget tells its host about an event with `Context::post(call)`. The call
joins the same FIFO batch. It runs when the outermost dispatch completes, after
every callback that led to it has returned. The host can then read, change, or
remove the widget that posted. The stock widgets post every host call. These
are a button's action, an input's change, submit, and cancel, a picker's
activation and cancel, the activation of a list row or a table cell, a
selector's choice, the call of a `Menu` row, the selection of a tab, a move in a
column chart, and a terminal's exit.

`Context::dispatch` stays synchronous. A command that needs a result, or that
must see its effect at once, dispatches. A notification posts.

A `Callback<T>` is a command of a host that takes an event which carries a `T`.
The host gives it to the widget, and the widget posts `callback.call(value)`.
`derive_commands` makes a constructor `callback_<command>` for each command,
beside `call_<command>`. The event gives the last user argument of the command,
so the type of that parameter is `T`, and a command that takes another type does
not compile. The constructor takes the context of the host and the arguments
before the last. A command without a user parameter makes a `Callback<()>`.
`Callback::without_value` turns that into a callback for any event, and drops
the value.

The calls of a callback name each argument as the command does, so a widget
never states a name. They run on exactly the node whose context made the
callback, also when the node is hidden or outside the open modal. That node must
own the command. The context that `with_widget_mut` passes to its closure
belongs to the widget that it changes, so a host makes the callback before the
call. A debug build panics where a callback is made in the wrong context, and
names both nodes. It also panics when `Setup::add_commands` did not register the
type of the host. In a release build, `post` refuses the calls of such a
callback.

Each event that takes a callback has two setters: one such as `with_on_submit`
for a new widget, and one such as `set_on_submit`, which replaces the callback.
Input and commands post events. A method that changes the widget for its host,
such as `Input::set_value` or `Tabs::insert_tab`, posts nothing.

`Input` and `SearchBar` take callbacks for three events. `on_change` and
`on_submit` carry the text, and `on_cancel` carries nothing. An edit from a key,
a paste, a command, or the clear intent posts `on_change` when it changed the
text. A posted value shows wherever its call does, so the host of a credential
takes `on_submit` without the value and reads the field.

`Tabs` posts the index of a tab to `on_select` when a click, `Tabs::select`, or
`Tabs::cycle` makes it active. `TabBar` posts the index of a clicked tab that is
not active, and leaves the change to its host.

`List` posts the key of a row to `on_activate` when a click, `List::activate`,
or Enter in a modal that admits `List::BINDINGS` activates it. The key names the
row that the user acted on, also when the rows change before the host's command
runs, and a host does nothing for a key that is gone. The command `activate` is
disabled while no row is selected, while no callback is set, and while the
host's command is disabled. A list with automatic keys gives a key that no
command can take, so its host drops the value and reads the selected row.

The items of a `Picker`, a `Selector`, and a `Dropdown` are `ItemLabel`s, and
`ItemLabel::key` names an item in its list. The widget posts that key, and
`Picker::update_items` finds the selected item by it, so a host can replace the
items of an open picker. The default key is the label. An item whose label can
change, or that can share its label with another item, returns a key of its own.
A host that needs the whole item drops the key and reads the item from the
widget.

`Picker` posts the key of the selected item to `on_activate` when Enter, a click
on that item, or `Picker::activate` activates it, and posts to `on_cancel` for
Esc and `Picker::cancel`. After an activation it stays open until its host closes
it, so a pick that fails keeps the list. A picker whose filter matches nothing
posts no activation, and its title shows `0 of N`.

`Selector` posts the key of an item to `on_choose` when a click or
`Selector::choose` chooses it, also when it was the choice already. The selector
consumes each press of the left button on it, so a mouse binding cannot act on
the same click again.

`TableView` posts a `CellKey`, the keys of the row and the column of the cell
under the cursor, to `on_activate` when `TableView::activate` runs. Enter in
`table_view.default_bindings()` offers `TableView::ACTIVATE_INTENT`, which does
the same. The host's command runs in the same dispatch, so the table still shows
the revision that the user acted on. A host does nothing for a cell that is gone.
The command `activate` is disabled while the table has no cells, while no
callback is set, and while the host's command is disabled. A table without a
callback declines the intent, so Enter reaches the bindings of the host. In the
other two cases Enter stays with the table and does nothing.

`Dropdown` shows its choice on one line, and its items in a popup. `open` or a
click opens the popup, which is a modal in the overlay layer, anchored to the
dropdown. An item that the user takes there, or `Dropdown::choose` with the index
of an item, closes the popup and posts the key of the item to `on_choose`, as a
selector does. `cancel`, Esc, and a press outside the popup close it, and post
nothing. The popup has a private framework group for its keys, so a host binds a
key to `open` and nothing else. `Dropdown::<T>::register` registers the popup
too, and a dropdown must be registered before it mounts.

`ColumnChart` posts to `on_move` when the cursor or the hover moved. One input
can move both, so the event carries nothing, and the host reads them from the
chart. `Terminal` posts its own node to `on_exit`, once, in the poll that sees
the process end. No input or command causes that event.

A `SearchBar` with a target searches it after each edit, shows what it found,
and then posts `on_change`. `SearchBar::set_target` takes the `SearchTarget` of a
`Searchable` view. The host runs a search of its own through `SearchBar::search`,
steps with `search_next`, and calls `refresh` when the view may have changed
without the bar. Without a target, the bar runs no search, and its host sets the
status. The bar owns a command, so an app that mounts one calls
`SearchBar::register`. `Root` and the Markdown reader register it.

`remove_after_dispatch` and `close_modal` remain the tools for a callback that
ends its own subtree. A posted command borrows its target while it runs. It can
remove the child that notified it, but not itself or an ancestor. A
removal or replacement that meets a running widget fails with an error that
names both remedies.

Admission resolves the target as `dispatch` would, from the call's explicit
target or from the posting node. It checks the arguments, and validates node
arguments, so a bad call fails from `post`. It does not read the command's
status, because the owner can still be borrowed. The request records the
target, its widget incarnation, the posting node, the event in scope, and the
kind of handler that was running.

Delivery dispatches the call to exactly the recorded node, inside its own
checkpoint. It replaces the event scope with exactly the recorded event, or
with none, and restores the scope on every exit. It revalidates node arguments
and reads the command's status. A target that is gone or replaced drops the
call without error. A node argument has no such protection, so a removed one
fails delivery.

A failed delivery stops the drain and discards the tail, as a lifecycle veto
does. It undoes neither widget state nor outside effects. Every outermost
boundary that routes input, and each mount in the render sweep, reports a
notice-class drain failure as a notice. The notice names the posting node and
the kind of handler that posted: a binding, a widget handler, or a poll. A
direct command call, `Canopy::with_context`, and a script call return the
failure. One drain runs at most 1,024 posted calls, so a command that posts
itself fails instead of looping.

Delivery is synchronous completion draining, not a later event-loop turn. A
Luau command call at the top of a script drains before it returns. A Luau
function bound to a key runs inside the key's boundary, so its later
statements run before the posted calls.

The drain pops a request before a posted call's dispatch opens its checkpoint,
so the batch's length checkpoints stay valid. A nested boundary neither drains
nor clears the queue, and the drain restores its state on every exit. Every
`pre_remove` and `on_unmount` runs sealed, on every removal path, so a cleanup
hook can neither post nor queue work.

Callbacks that run outside any dispatch boundary would leave posted calls
waiting for an unrelated later drain. `Canopy::replace_root` therefore runs in
a boundary, and the render sweep mounts each node in its own boundary. The
sweep skips a node that a delivered call removed. Draining whenever the
outermost callback returns would run host commands inside tree edits, so the
drain points stay at boundaries.

## Layout

Layout starts at the root with the terminal size. Each node gets an outer
rectangle relative to its parent's content origin. Padding produces content size.
The parent's direction, sizing, gap, alignment, display, and overflow settings
place its children.

`Layout::validate()` checks author-facing layout contracts: min must not exceed
max, flex weights must be non-zero, and padding arithmetic must not overflow.
The engine still uses saturating arithmetic internally so invalid or extreme
geometry does not panic.

Fixed outer sizes use `fixed_width()` and `fixed_height()`. Each sets equal min
and max bounds on its axis, and sets the axis to `Sizing::Measure`. A fixed axis
is never a flex axis, so a flex parent gives the child exactly its size. There is
no separate fixed-size enum.

A row or a column first sizes its measured children. Its flex children then
share the space that remains by weight, within the min and max bounds of each
child on the main axis. A `max_width_fraction` bound counts as a max. A share
that a bound clamps stays at the bound, and the other flex children share the
rest by weight again, until no share changes. A child with a max below its share
thus frees the rest for its siblings, as in CSS flexbox. When the minimums alone
exceed the space, each child takes its minimum, and the children overflow. A
measurement of the row and its final layout use the same allocation.

`Layout::max_width_fraction()` bounds an outer width by a `Fraction` of the
parent's width budget: the parent's content width, less the gaps between its
displayed children in a row. The root uses the screen width. The parent
resolves the fraction once and applies the same bound when it measures the
child and when it allocates the child's final width, so a child's reduced share
never shrinks the bound again. The bound rounds down, joins `max_width` by
taking the smaller, and yields to `min_width`. A measurement without a width
bound reports the child's natural width, and the fraction applies once the
parent has a finite allocation.

`Layout::center_natural()` centers the children of a column or a stack, and
keeps their full extent to the right. The parent measures each child under an
unbounded width, and keeps the result within the child's width bounds, which
gives the child's natural width. The child starts where that width would sit
centered, and extends to the end of the content area, or as far as its bounds
allow. Content at its left edge then reads centered, and its scrollbar stays at
the parent's right edge. A child that measures zero has no natural width and fills.
A row rejects the setting.

`Layout::collapsed()` takes a node out of the layout of its parent: it gets no
room, no share of the flex space, and no gap. A widget returns it while it has
nothing to show, as a `KeyHint` does while no key reaches its action.
`Context::set_hidden` is the switch of the host. Neither one changes the other,
so a host can hide a node that also collapses itself. A collapsed node mounts as
any other, and a hidden node mounts only once it shows. A snapshot reports
neither as displayed. Commands still reach a collapsed node, so one can bring it
back, and a modal inside it stays open.

Measurement is an infallible widget hook. A widget returns a fixed content size
or asks layout to wrap visible children. Layout may measure a widget several
times in one pass.

Canvas calculation is also infallible. It returns the scrollable content extent,
which is at least the content size. Layout clamps scroll after every pass.

Scrolling and revealing are separate. `Context::scroll()` and `scroll_node()`
apply a `ScrollOp` and move a view at once. A `ScrollOp` scrolls to an offset,
by an offset, or by a count of lines or pages. A page is the view extent less
one line, so consecutive pages keep one line of overlap. `Context::reveal_area()`,
`reveal_anchor()`, and `reveal_node()` queue requests that run after layout
settles the geometry they show, so a widget can change content and reveal it in
the same turn. `reveal_anchor()` asks `Widget::reveal_anchor()` for a rectangle
using the final content size. The editor reveals its cursor this way.

Neither operation can express the other: a scroll moves now, and a reveal waits
for layout. A scrollbar owner scrolls a node other than itself, so
`scroll_node()` takes a node. The three reveals take different targets: a
rectangle of the node's canvas, an anchor the widget computes after layout, and
a node in its ancestor views.

Each node holds one local request, an area or an anchor, and one request to
reveal the node in its ancestor views. A later call replaces its slot. Every
scroll and reveal takes an increasing call-order stamp, and each view records
the stamp of the last scroll or reveal it accepted, including one that needed
no movement. A focus change queues a nearest-edge reveal of the focused node.

After measurement and canvas sizing, layout publishes views and runs focus
recovery. It then applies the pending requests in call order. A local request
moves its own view. A node request starts with the node's outer rectangle in its
parent's canvas. At each view out to the active modal region or the root, it
moves the view, clips the area to what the view now shows, and translates the
result into the next canvas through the view's position and padding. A view
with a newer stamp keeps its offset but still clips the area. Layout then
publishes the moved views, and settles again the floors and the anchors that
moved with them.

`RevealAlign::Nearest` makes the smallest move and keeps a view that already
lies inside a larger area. `RevealAlign::Center` centers each axis on which the
area is shorter than the view. A request waits while its node is hidden,
detached, zero-sized, or outside the active modal region. The stamps stop a
returning request from overriding newer intent. Removal discards requests,
replacement clears requests and stamps, and structural rollback restores them
with the node.

`Scroll` is a container whose canvas spans its children on the axes it
scrolls. Those axes measure children without a bound, and the other axis stays
bounded. Content that must grow uses measured or fixed sizing on a scrolling
axis; flex children share only the space that remains.

Hidden nodes do not participate in visible layout. Layout clears their subtree
caches, but each node keeps its scroll, which is the place of the user. The
layout that shows the node again clamps the scroll to the canvas of that time.
Until then nothing says how far the content goes, so a `ScrollOp` moves a hidden
view only toward the start, and a navigation intent does not move it. A host
that wants a view to open at its top scrolls it to `Point::ZERO`.

Layout errors must surface. Re-entrant widget access and missing nodes must not
become zero measurements or fallback canvases.

### Rows that a widget draws

A list whose rows are nodes is a `List`. A widget that draws its own rows embeds
a `canopy_widgets::rows::Rows`, as `PickerList`, `Menu`, `Selector`, and the
options panel do. `Rows` draws nothing. It holds a key and a height for each row,
the blank lines between two rows, and the selected row. A row without a key is a
heading, which the cursor passes over.

`set` replaces the rows and keeps the selection by its key. When the selected row
is gone, the selection moves to the nearest old row below it that is still there,
or else above it. A widget whose rows change their height with the width calls
`set` again with the same keys.

The widget returns `Rows::anchor` from `reveal_anchor()` and `Rows::height` from
`canvas()`, and draws the rows that `visible` gives, which are those in view. It
observes its own layout, and calls `Rows::keep_in_view` from its poll, so that a
view that gets shorter or narrower keeps the selection that it showed. A view
that hides and shows again keeps its place in the same way. It passes
a navigation intent to `navigate`, which moves the cursor and reveals the
selection. `press` selects the row under a click, and says whether the row was
selected already. In a `PickerList`, a `Menu`, and the options panel, a click on
the selected row does what Enter does. In a `Selector`, each click on a row
chooses it.

## Adaptive frames

A cell border is a drawing attribute. It leaves text, cursor positions,
selection, and character widths on the ordinary grid. The session negotiates
one of three modes before measuring the first view.

| `FrameMode` | Outline | Scrollbar hit area |
| --- | --- | --- |
| `Glyphs` | Box drawing characters in reserved rows and columns | The corresponding border cells |
| `Gutters` | Graphical strokes in reserved cells | The full strip, with cell input |
| `Precise` | Graphical strokes in reserved cells | The full strip, with pixel input |

The terminal backend queries Kitty, mouse modes, cell pitch and the version
one cell-border protocol on the same input stream. Primary device attributes
end the batch. Only a complete border reply enables strokes. Precise mode
also requires a confirmed pixel encoding and a usable cell pitch. A
multiplexer or embedded shell that cannot relay attributes must leave the
query unanswered.

Both graphical modes require a measured cell pitch and the complete
itty junction profile. Look for `junction`, `arm-colors`, `overlay-fills`,
`overlay-gap`, `junction-style` and their prerequisites, including
`offset`. A host advertising only the original cell border draft gets
glyphs. Headless sessions use 17 × 37 pixels as the reference pitch.
Color, Kitty images and pixel input are independent of this choice.

Use the usual constructors for frames, framed columns, dialogs, bordered
buttons and bordered tabs. Headless sessions start in precise mode.
Live sessions use glyphs when the terminal lacks cell borders. Request
them explicitly with `--glyph-frames` in apps using `LaunchArgs`, or set
`canopy::terminal::RunOptions::force_glyphs`. For tests, select the initial
layout with `Harness::builder(root).frame_mode(mode)`. Change it later
with `harness.canopy.set_frame_mode(mode)` before rendering.

Every graphical line is a junction in a reserved cell. Two opposite
arms draw a straight line. Two adjacent arms turn a corner. Three form a
T. Each region either has an opaque fill or shows the pixel underneath.
The terminal paints the rule after the character and images.

A photo or video reaches the outer curve of a dialog on all sides.
Letters behind a horizontal edge can show through with one stroke width
of their own background between them and the ink. This holds for every
frame that covers what another widget painted, whether or not it is an
overlay. Vertical sides stay clear of letters. A wide glyph must fit
entirely on one visible edge. Covering part of an inline icon clears the
entire icon. The dialog keeps the full hit target, including the strip
where the backdrop shows.
In monochrome mode Canopy uses the terminal colors and blanks the rim.

### A padded dialog

The body receives the space left after the title, tracks and padding.
Margins surround the dialog. Padding belongs to its ground.

Set `FrameSpec.clearance` to adjust the gap inside the reserved strip.
Both axes use 1/256 of the cell **width**. The default of 128 gives
eight pixels on a 17 × 37 grid. Canopy rounds to pixels and keeps at
least one pixel free on each side of a displaced stroke. This setting
does not change the layout. Use `padding` for extra whole cells.

```rust
use canopy::layout::Edges;
use canopy_widgets::{Dialog, FrameSpec, Track};

let mut spec = FrameSpec::framed();
spec.padding = Edges::new(1, 2, 1, 2);
spec.vertical = Track::Off;
spec.horizontal = Track::Off;
let dialog = Dialog::new()
    .with_frame_spec(spec)?
    .with_title("Choose a checkout");
```

`FrameSpec.width` and `FrameSpec.pattern` apply to the whole outline.
Each entry in `sides` gives a style path or omits that side. A rounded
elbow needs a solid line with one ink source. Corners between distinct
sources stay square even when both colors happen to match. Use square
corners for double, dashed and dotted outlines. Connected columns need
solid outlines and matching geometry for their normal and focused looks.

### Titles and shared edges

Use `FrameSpec::panel()` for joined panes, `dialog()` for overlays,
`inset()` for a square control and `group()` for a single top rule.
Both native rules and fallback glyphs use the same fitted title.
Stock titles occupy the top rule. An inline title gives a fixed box
one more body row and lets a measured dialog shrink by one row.

```rust
use canopy_widgets::{CaptionPlacement, Dialog};

let compact = Dialog::new().with_title("Settings");
let separate = Dialog::new()
    .with_title("Settings")
    .with_caption_placement(CaptionPlacement::Separate);
```

An inline title centers the top stroke on the row, including the corners,
shared junctions and untitled peers. Other edges keep their usual clearance.
The end label fits first. Each title gets a space on either side, with
one visible rule cell between tabs and beside each corner. A lower divider
stops a cell short of the tab. If the adjacent cell is a T, its bar stays
intact. The two regions on the title side join and take the divider
owner's ground. The painter shortens titles at grapheme
boundaries or hides them when space runs out. The inspector retains the full
text. The tab and its spaces cover any text or video behind them.

Set the title background explicitly to color the tab. Otherwise it follows
the panel fill across the same gradient or animation. A group without a fill
keeps the background of each cell. For a caption with controls, reserve a
separate header. Low-level `FrameInsets` default to that placement. A missing
top rule also puts the header on its own row. Check the fitted placement in
`FrameLayout.caption_placement`. Footers and scroll tracks keep their rows.

Use `set_header_reserved(true)` to keep the layout stable across title
changes. FileSelect uses this for split paths and tracked edits.

### Measuring and drawing

Measure a control with the same mode that paints it. For example, use
`button.size(ctx.frame_mode())`. Use `MeasureConstraints::frame_mode` in a
measurement callback. The layout driver records the resolved geometry
in `View::frame`. Its rectangles are local to the outer box. Follow the
resolved geometry when a parent overrides padding or clips the widget.

Declare a frame with `Render::frame_outline` and `Render::frame_ground`.
Declare all the panes of a row before painting their interiors. Canopy
defers perimeter cells until the widget tree has painted. It first
resolves visible rules using ownership, later writes, masks and foreground
occupancy. Then it checks complete backdrop graphemes against those
rules. A retained letter cannot change the shape of a neighboring line.

On a shared divider the focused pane supplies the center ink. Ties go
to the right or lower pane. Each pane colors its own arm. A thumb takes
precedence over a mark, and a mark takes precedence over the track.
Where a straight solid dialog edge crosses a divider, the dialog owns
the bar and center. The exposed stem keeps its own color and meets the
bar at the bar’s width. At a rounded corner or patterned bar the upper
rule wins and the facing lower pane supplies the exterior ground.

Canopy sends rectangles of complete junctions after text and images.
It clears a removed rule with a full border clear. A rule change alone
does not rewrite text. Inspect `canopy.snapshot().frame_mode` and
`canopy.snapshot().borders` in Luau.

## Scrollbars

Each node owns its canvas and scroll offset. Layout allocates the viewport, the
canvas defines the scroll range, and the widgets around a node display and
control that state. A node never draws its own scrollbar.

A widget that returns true from `Widget::owns_scrollbars()` displays positions
for its subtree. `Frame` is one. `scrollbar::scroll_target()` resolves the node
an owner draws for one axis. It starts at the owner's children and visits the
settled views. It skips nodes with no visible content, which include hidden and
display-suppressed nodes. It stops at a nested owner, so no node has two owners
on one axis, and it returns a node whose canvas exceeds its content on that
axis without descending further. Siblings combine: one result is unique, more
than one is ambiguous, and an ambiguous subtree makes every enclosing result
ambiguous. An ambiguous or empty result draws nothing. The target's viewport is
its content rectangle, clipped by every ancestor's content and by the screen.

A frame draws the vertical target on its right border and the horizontal target
on its bottom border. The track covers only the border cells beside the target's
viewport, so corners, tab bars, headers, and footers stay plain. A track exists
only when the target reaches the border: every node from the target up to the
frame's child ends at its parent's content edge on that side. A sidebar beside
the target therefore removes the vertical track.

A thumb covers whole cells. Both of its ends round to the nearest cell, and a
thumb is at least one cell long. A drag inverts the same rounding, so the thumb
stays under the pointer and its last position reaches the final offset.

`Columns` owns the vertical track on each pane’s right side. A framed
row reserves a one-cell rim and one column per shared divider in every
mode. Three panes across 80 columns share 76 columns for their bodies.
The track scrolls the left pane even when the right pane has focus. Headers and footers keep plain rules. Horizontal
overflow scrolls through wheel input.

Layout-only grouping uses `Container`, which supplies a row, column, stack, or
any other layout and has no other behavior. A parent sets each child's sizing
through layout overrides such as `LayoutOverride::flex_vertical()` and
`LayoutOverride::fixed_height()`. `Context::set_layout_override` is the one layout
setter. It replaces the node's whole override. The child keeps each field that
its parent does not set. `LayoutOverride::fill()` sets the width and the height
to flex, so the child also keeps its padding, direction, and bounds. An override
sets a bound, but does not lift one that the widget set.

Painting and input resolve the same tracks. Wheel input on a track scrolls the
target with `Context::scroll_node` only when the step can move. A press starts
a drag that stores the target, the track, and the pointer's offset within the
thumb. Each later event and render resolves the track again. A drag continues
while the same target and track exist, against the target's current range. It
ends when either changes. It also ends when another node takes mouse capture,
without releasing that node's capture. Rendering cannot release capture, so a
render that finds the drag invalid draws no active thumb, and the next event
releases capture.

## Rendering

The frame pipeline has five words. To prepare is to build a frame: mount pending
nodes, run layout, render, and publish. To render is widget painting only:
Canopy renders visible nodes in tree order into an offscreen buffer, then
paints the cursors that nodes declared. To publish is to make a `FrameSnapshot` current; the
snapshot owns its buffer through an `Arc<TermBuf>`. To emit is to write a
buffer to a backend, in full (`TermBuf::emit`) or as a diff against the last
emitted buffer (`TermBuf::emit_diff`). To flush is only to push backend bytes.

Publishing and emitting keep separate baselines, and share buffers rather than
copying them. Observation can refresh the published snapshot without changing
the backend diff baseline. The baseline
advances only after output and backend flush succeed. Each emitted frame flushes
the backend once. Any backend failure
invalidates it, so the next attempt repaints in full. A failed write may have
already changed the terminal, making a repeated diff unsafe.

Widgets draw through `Render` in local coordinates. The runtime clips to the view,
translates to terminal coordinates, and applies style effects.

Mouse events reach a widget relative to its content origin, before scroll. The
location is signed: a point in padding above or left of the content is negative,
and a captured drag can lie anywhere. `View::outer_point()`,
`View::viewport_point()`, and `View::content_point()` return the cell under the
pointer in each coordinate space, or nothing when the pointer is outside it. A
widget hit-tests in the same space it paints. The conversions between spaces,
such as `View::viewport_to_screen()`, take any point and clamp the result.
Geometry operations do not fail: a row outside its rectangle is an empty line,
so a widget needs no check for a view that is too small to show it.

`TermBuf` owns grapheme writes. It stores a base cell plus continuation cells for
wide graphemes, clips text by display columns, and clears stale continuation
cells when narrower text overwrites wider text.

Diff rendering must produce the same terminal state as a full repaint. Tests
replay diff operations into an in-memory backend and compare the resulting screen
with full render output.

If a pre-render hook marks layout dirty, Canopy runs layout again before
rendering. Rendering must not rely on stale views.

### Block mosaics

The `canopy-mosaic` crate draws pictures and large text with block mosaic
characters, and depends on nothing in Canopy. Each cell is an 8×8 matrix of
pixels. The matcher finds the symbol and the two pens that reproduce the matrix
at the least cost. It rounds the means of the two parts of each candidate mask
to the pens that it would emit, and scores the squared error of those pens
exactly in integers, over subset-sum tables of each run of four pixels, so
exact search over every symbol of a tier is cheap. A mask and its inverse are
one symbol with the pens swapped, and ties go to the family that more
terminals draw well.

Squared error alone weighs a spur of ink that hangs off a stroke no more than
an edge that moves a little, but the eye sees the spur at once. So the cost
adds stray: the squared distance of each pixel outside the range of each
channel that the matrix holds near it, across cell edges. Near is a pixel
across and half a pixel down, the values midway between a pixel and those
above and below it, since a terminal draws a matrix pixel half as wide as it
is tall, and so a spur one pixel long strays. Stray counts three times over:
on the `mosaic-score` suite, stray falls steeply as its weight rises to that,
and beyond it each step costs more in difference than it saves. Crisp text,
whose pens are only full ink or bare ground, counts ink as explained wherever
any ink is near. Stray is never negative, so only the few candidates whose
squared error is below the least cost so far need their stray scored, and the
search stays exact.

The shapes of the characters come from their Unicode names, and a fixture of
those names, extracted from `UnicodeData.txt`, checks them. The same shapes
give the masks that the matcher searches, the glyphs that screenshots draw,
and the displays that the quality harness scores, so the three cannot
disagree. The harness keeps baselines for a corpus of images and text in every
tier, of fidelity and of stray, and fails when either drops.

`mosaic-score` measures the drawing as a person sees it, to guide work on the
matcher. Its suite holds photographs, generated images, and text in four fonts
at seven sizes, antialiased and crisp, on tall cells and on the square cells
that font banners use. A banner item sets one word at several
offsets within a cell, since where a stroke ends in a cell decides which
symbol draws it. A display model draws each cell from its Unicode geometry at
16 by 32 device pixels, and mixes the two colors of a pixel in linear light.
The reference is the item itself at those pixels. S-CIELAB blurs both as the
eye does, at 3 and at 6 cell columns to a degree of visual angle. Two metrics
compare them. Difference is the mean CIEDE2000 difference that remains. Stray
clamps the display into the range of each channel that the reference holds
within two device pixels each way, and takes the CIEDE2000 difference of the
display from that explained display, pooled as a Minkowski mean of exponent
4, so a few strong marks outweigh a wide faint shade. The filters follow the
reference implementation of Zhang and Wandell, and the CIEDE2000 follows the
test data of Sharma, Wu, and Dalal. Groups of images, antialiased text, and
crisp text score the geometric mean of their items, and the suite the
geometric mean of its groups. `cargo xtask score` compares a run with the
committed baseline, and `--check` fails when a group or the suite regresses
in any tier or metric.

Which symbols a terminal draws well depends on the terminal and its font, so
the application sets `Glyphs`: `Full`, the default, or `Blocks`. Layout reads
it from `MeasureConstraints`, which keys the measure cache on it, and rendering
reads it from `Render::glyphs`, so a widget measures as it draws. A change lays
the frame out again. `ImageView` matches in RGB and caches its cells by view,
zoom, tier, and the ground of each cell, and applies the effect stack after the
cache. `FontBanner` matches coverage, so its colors stay in the style system,
and gradients and motion still resolve at emission. `BigText` draws its bitmap
faces on an octant grid where the full glyphs allow it, by direct lookup.

### Soft cursors

Canopy draws its own cursors. The terminal cursor stays hidden for the whole
session, so snapshots, screen dumps, and headless runs see every cursor, and
style effects apply to cursor cells like any other cells.

A widget declares a cursor while it renders, with `Render::cursor(location,
CursorRequest)`. The request names a role, such as `cursor/vi/insert`, and can
replace the color, shape, or motion of the role. Canopy clips the declaration
to the node's visible view. A node holds at most one cursor.

After the tree renders, Canopy resolves each role to a `CursorLook` and paints
it. The primary cursor is the declaration of the deepest node on the focus
path. It takes the motion of its look. Every other cursor is a steady
secondary cursor. `FrameSnapshot::cursors` records every painted cursor, the
primary cursor first. After each emission, the backend moves the hidden
terminal cursor to the primary cursor, where input methods and screen
magnifiers look for it.

### Motion at emission

A paint can change over time: `Paint::Animated` holds an `Animation`, and a
`GradientSpec` can drift. Motion belongs to emission. Rendering writes the
rest color of every moving paint, and the published buffer stays at rest, so
snapshots, screen text, and tests do not depend on time.

The `TermBuf` keeps a motion record for each moving grapheme. Every write to a
cell clears the record of the grapheme it overwrites, so a later layer, such as
a modal or a cursor, owns its cells. `emit_frame` writes the current colors of
the moving cells over a copy of the published buffer, then diffs that against
the last emitted buffer. The composed buffer becomes the new baseline. A motion
record applies one style to its whole grapheme, so wide graphemes stay
canonical.

Motion is emitted only when an adapter sets it live. The terminal adapter does;
headless evaluation and the test harness keep every cell at rest unless a test
calls `Canopy::set_motion_live`. `MotionSettings` can turn motion off, limit
continuous samples per second, and set two pauses. After the idle pause without
input, five minutes by default, repeating motion holds at rest and sets no
deadline. After the blink pause, ten seconds by default, the primary cursor
shows steady. Repeating motion also rests while the terminal lacks focus. A
paint with `Pause::Never` ignores the idle pause and focus.

A widget that animates by itself asks `ViewContext::motion_active` in its poll,
and stops its polls while the answer is false. The runtime notes a poll that got
that answer, and polls the widget again when motion turns on, so the widget needs
no wake for it.

## Runtime Turns

`Canopy::turn(TurnInput)` drives input, background wakes, evaluation start or cancellation,
and explicit preparation. `TurnOutcome` reports the published `FrameId`, whether
moving cells changed without a new frame, evaluation admission, unticketed
completion, and exit status. A failed turn returns a `TurnError`, which holds
the error and any exit status the turn requested before it failed: a turn takes
the exit request on every path, so none survives into the next turn.
Ticket-backed evaluations complete through their `EvalTicket`. Crossterm, headless evaluation, and the test harness use
this driver.

`TurnInput::Events` carries the input events that arrived together. The turn dispatches
them in order and prepares one frame, so a burst of input costs one render.
Before each event after the first, the turn polls the nodes that earlier events
woke, so work an input leaves for a poll, such as closing an inspector, lands
before the next input, as it would had the inputs arrived apart. Layout
settles before each mouse event that follows another event, so hit testing sees
current geometry. The terminal adapter drains waiting input into a bounded batch
and collapses consecutive pointer moves, and drags with the same button, to the
latest position.

Dispatch completion restores widget cells and applies queued removals before layout.
The driver services bounded native automation work, due polls, node wakes, and
ready VM segments. It then prepares layout, paints, and publishes changed state.
Evaluation tickets complete after preparation. Publication wakes parked predicates
for a later turn.

Headless evaluation drives these turns on Ruau's cached blocking runtime and
yields between ready turns. Each VM poll has an instruction quantum, independent
of the total gas and timeout limits. Synchronous script callbacks also use this
runtime bridge. No foreign executor or unconstrained Tokio scope drives scripts.
The MCP transport owns only factory handles and results; bounded blocking workers
own headless applications. Live evaluation stays on the UI thread, and dropping
a ticket wakes that driver to cancel its work.

The runtime records pending frame work as one invalidation level. The levels are
ordered: layout includes paint, paint includes the snapshot, and semantics
republishes the snapshot only. A mutation raises the level to what it needs and
never lowers it. Settling layout between batched events runs only when layout is
pending. Frame preparation runs when any level is pending, and it lays out and
paints the whole tree. Between the two it polls the widgets that observe a node
that layout resized, once each, and settles layout once more. If that layout
resizes an observed node again, the observers poll in the next frame, so a poll
that changes the size each time repaints without end. Failed mutations retain
invalidation for state they changed. Read-only automation does not request a
redraw. `Canopy::render` prepares a frame and emits it to a given backend;
headless MCP evaluation and rendering tests use it. Scripts prepare pending
changes with `canopy.prepare()` when they need snapshots or geometry before the
next turn.

Every mutable widget callback invalidates layout before it runs, so any
mutable callback repaints the whole frame. There is no per-node damage
tracking. Widgets can therefore read other nodes while they render, and still
repaint when a callback changes what they read. canopy-fileselect relies on
this: its footer reads the file selector during render, and its listings read
another node's focus. Any narrower invalidation must keep this guarantee.

Poll deadlines belong to the driver. There is no eager scheduler thread per
application. The next change of a moving cell is also a driver deadline: the
next stop edge of a held animation, or the next sample of a continuous one. A
turn at that deadline reports motion only when an emitted color would change,
and the adapter then emits with no layout or render. The terminal adapter, headless evaluation, and the test
harness share one work selector. It waits on adapter input, runtime
notifications, and the next driver deadline, and it takes ready sources in
rotating order, so a source that stays ready cannot starve the others. Tests can
install `testing::ManualClock` before initialization, advance it, then deliver
`TurnInput::Wake`. `Harness::wait_until` runs real turns through the same selector
until a condition holds, which is the native counterpart of Luau
`canopy.wait_for`.

A Rust test finds text on the screen rather than counting its cells.
`Harness::screen` returns the screen as Luau `canopy.screen_text()` does,
`Harness::locate` returns the cells of the first match of a text by rows, as
Luau `canopy.find_text` does, and `Harness::click_text` clicks its first cell. `BufTest::style_of` returns the
style of that cell. A match lies in one row and is whole graphemes, so text
after a wide character has its true column.

## Event Routing

Input arrives as typed events. `Core` owns one flat `InputMap` with complete
records for application and framework bindings. Each record contains its
normalized input, tier, path matcher, description, source, target, phase, and
insertion order. Application targets call Luau functions or dispatch stored
commands. Framework targets dispatch commands.

A `BindingTier` is a binding's resolution layer, and its variant order is the
resolution order: `Framework(group)`, `Global`, `Mode(name)`, then `Default`.
The resolver checks the framework groups that the top modal admits first, in
the order that the modal lists them. A modal also admits every global binding,
so a key such as help works everywhere. Without a modal, the resolver checks the
global tier, active modes from newest to oldest, and then the default tier. An
open menu ends that search, so a key it does not bind resolves to nothing.
Path specificity and insertion order select a winner within one tier.
`Setup::bind` installs a binding in any tier: a framework tier is registered
idempotently and takes a command or an intent, and an application tier replaces
any binding with the same tier, input, and path. `Setup::keys` installs a table
of framework bindings that share a group and a path. Scripts install only the
three application tiers. `canopy.rebind` moves the bindings of a key in any tier
to other keys. It never takes Escape from a framework group, nor gives Escape to
another action of one, because Escape is the way out of a modal.

The binding phase chooses dispatch before widget input or after the widget
ignores it. The default phase is `after_widget`, and the path filter has no
effect on the phase. Key and mouse bindings take either phase. The phase
belongs to the winner at one route node, so an early binding on an ancestor
still runs after every descendant declines.

An application can also bind a key to an `Intent` instead of a command or
callback. An intent is a built-in `NavIntent` or an `IntentName`, such as
`canopy.clear`. A name is dotted, and `IntentName::new` panics on a malformed
one, so a malformed constant does not compile. Each widget type registers the
names it implements in the catalog with `Setup::register_intent`, from its
`Register` impl. The catalog refuses a second description for a name and the
name of a navigation intent. It resolves the string of a script to an `Intent`
once, when the script binds it, and renders the names in the application's Luau
API. A name promises a bindable operation, not a consumer in every state. At
each node the resolver ranks candidates, and an intent candidate is eligible
only when that node's widget accepts the intent in its current state. A dormant
intent falls through to the next candidate at the same node, so it never shadows
a usable binding.

A command candidate follows the same rule: it is eligible only when its command
has a target that shows. Lookup skips a hidden node and everything under it,
because a widget the user cannot see offers nothing to act on. A binding to a
hidden widget's command is therefore dormant: its key falls through, and help
does not list it until the widget shows. An application binds a widget's
commands where they make sense and hides the widget when it has nothing to show,
and help follows without further work. An exact target names its node outright,
so it reaches a hidden node.

`Setup::add_commands` records the commands of a widget type, and lookup matches
a node by its type, so a parent can name a node freely. Each type of a generic
widget registers its own commands. `Selector<String>` and `Selector<Theme>` both
have `selector::choose`, and a call runs the one of the node that it reaches.
Types that share a command must agree on its owner, name, parameters, result,
and documentation, or the registration fails. A node whose type registered no
commands is never a target. When only such a node has the name of the owner, a
call fails with `CommandError::UnregisteredType`, which names the node.

An eligible intent runs before the node's raw key handler, so its stored phase
is always `before_widget`, and an explicit `after_widget` on one is an error.
`Widget::accepts_intent` decides whether the widget consumes the key. After an
accept, the route calls `Widget::on_intent` and stops, also when the call fails.
A widget that reads some keys itself, such as the letters of its rows, takes them
from `ViewContext::offered_key`, which names the key whose binding offers the
intent. It declines the intent for such a key, and then gets the key itself. The
same intent on another key still reaches it, so the user can move the keys with
`canopy.rebind`.
A host can also call `on_intent` directly: a widget with nothing to do for the
intent does nothing, and that is no error. A menu closes before its intent runs,
and an intent without a consumer only closes the menu, as an unbound key does.

`ModalOptions::new(owner, modal, focus)` describes a framework modal, which
admits only global bindings. `ModalOptions::with_groups` admits framework
groups, and at each node of the route the first group that binds a key wins.
`with_intents` admits the application bindings of the listed intents, and the
key acts only while a widget inside the modal accepts the intent.
`with_scoped_bindings` makes a scoped modal, which also admits the application
bindings whose path names a node inside its owner, and the keys of a menu that
they open. The Markdown inspector uses it to keep the menus of its host.
`with_dim_target` names a subtree to dim while the modal is open. The options own
their lists, so a widget can join the groups of its host with its own.

A widget that runs inside modals ships a framework group from its `Register`
impl: `Confirm::BINDINGS`, `Answers::BINDINGS`, `Picker::BINDINGS`, and
`List::BINDINGS`. A host admits its own group plus the groups of the widgets
inside the modal, so it never re-declares their keys. The groups apply in the
order that the host gives them. The Enter of `List::BINDINGS` and
`Picker::BINDINGS` runs a command, so it takes the key also when the widget has
no callback. A host with an Enter of its own puts its group first.
`Setup::keys(group, path)` starts such a group as a `KeyTable`, a chain of `key`
and `mouse` entries that `bind` installs together or not at all. `nav(item)` adds
the shared keys of a list: the arrows, `j` and `k`, the page keys and Space, Home
and `g`, and End and `G`. The table of `List` adds Enter, which activates the
selected row. `scroll(item)` adds the same keys for a view without a selection. A
later entry replaces an earlier one for the same key, so a table can give Space
another action. The commands of a table run after the widget, unless the table
has `before_widget()`. A table that binds Escape binds it to the action that
closes the modal, declines it, or goes back.

An inline widget, such as Button, Selector, or TableView, keeps a default-binding
script at the application tier instead, as Root does. Its script binds the keys
that are its own, and `nav.default_bindings()` binds the shared navigation keys
for all of them. A command keeps its key also when it is disabled or has nothing
to do, so the scripts of Dropdown and TableReader leave out Escape, which the
host then gets. The script of TableView binds Escape to `CLEAR_INTENT`, which a
table with nothing to clear declines, and Enter to `TableView::ACTIVATE_INTENT`,
which a table without a callback declines. The keys of the answers of an
`Answers` row depend on their labels, so the row accepts them itself rather than
as bindings, and help does not list them. The keys of `Answers::BINDINGS` and
`Confirm::BINDINGS` bind on the row and on the dialog, and not on the buttons,
which are first on the route. The row thus gets the key of an answer first, also
when the user moved another key onto it.

`Confirm`, `Menu`, `Picker`, and `Prompt` open their own modal. Each has an `open`
function that takes the widget, the owner of the modal, and a request, and
returns the token of the modal. It admits the framework groups that the widget
needs. An open fails while the widget is open, and with `Error::ModalClosing`
while the widget closes. A failed open changes nothing that shows. A host that
closes the widget itself, or asks whether it is open, records the token with
`ModalSession::open_with`.

`Confirm::open` asks a question, and the `closing` of the request says who closes
the dialog. `Menu::open` offers rows with a key, a label, and a call. The menu
closes itself for Esc and `q`, and before it posts the call of the row that the
user activates. The call then runs with the focus back in the application, and it
can open the next modal. When the post refuses the call, the menu stays open. The
command `activate` is disabled for a row without a call and while the menu is
closed. A row whose call is disabled still closes the menu, and a notice gives
the reason.

`Picker::open` lists items, with a filter. The modal also admits `CLEAR_INTENT`,
so the clear key of the application empties the filter. Esc closes the picker, or
posts to the `on_cancel` of the request. `PickerRequest::with_groups` admits the
keys of the host before those of the picker. The commands of these keys resolve
up the tree, so such a picker sits under its host and not in the overlay layer.
The host adds it with `Context::add_child`, which shows it, and hides it until
the first open. A host whose modal holds more than a picker opens that modal
itself, and admits `Picker::BINDINGS` and `CLEAR_INTENT`.

`Prompt::open` asks for one line of text. Enter posts the text to the `on_submit`
of the request, and Esc closes the prompt. The prompt stays open after Enter: the
host closes it, or refuses the text with `Prompt::set_error`, which shows the
reason under the field until the next edit. The field reads Enter and Esc itself,
so the modal admits `CLEAR_INTENT` and no framework group. The value shows in
semantics, so a prompt is not for a secret.

Core registers the navigation intents (`input::NavIntent`) in every catalog.
A node accepts one when its widget does, or when its view can move that way and
its widget declines the key. The runtime then applies the scroll itself, as it
does for the wheel, so widgets need no scroll or page commands of their own. A
key that the widget takes itself is left to it: `j` bound to `canopy.nav.down`
scrolls a text view, and types in an Editor whose text is longer than its view.
No widget gets the key that a menu waits for, so there the intent scrolls.
`NavIntent::scroll_op` gives that scroll: a line, a page, or the top or the
bottom of the canvas, which keep the horizontal offset.

A widget that declines a navigation intent can name another node to scroll
with `Widget::scroll_target`. A pane that holds the keyboard then scrolls the
view inside it. The intent is a parameter, so a pane can forward the vertical
intents alone. When the target cannot move, the route offers the intent to the
next node.

A key has the same two halves as an intent. `Widget::accepts_key` says whether
the widget consumes a key now, and `Widget::on_key` acts on a key that the
widget accepted. `accepts_key` only reads: routing, help, and automation all ask
it, and its default declines every key. The key is consumed once the widget
accepts it, also when `on_key` fails. A widget that declines a key gets no
handler call, so the key causes no layout and no paint there, and the route goes
on. A widget that forwards keys to another widget asks that widget first. A
widget that cannot be read, because it is running the callback that asks,
declines. `Widget::on_event` handles mouse, paste, and focus events, and never
gets a key.

A widget that waits for the next key of a sequence does not see an input that a
binding, an intent, or another widget takes in between. It can read
`ViewContext::input_count`, which counts the keys, pastes, button presses, and
wheel steps that ended. A vi prefix of an Editor waits for the next input only,
so a binding that runs before the editor cancels it. A call of the host is no
input, so a call that changes the text or moves the cursor, such as
`Editor::replace` from a poll, ends the prefix itself.

Routing and `available_bindings` call the same selection at each node in the
focus-to-root route. Availability returns an owned snapshot with one effective
winner per normalized key in `bindings`, and one per normalized mouse input in
`mouse_bindings`. An action row needs an accepting widget, while an ordinary
target claims the key when the route reaches it. Every row carries the same
description, tier, route, target kind, phase, command availability, and source.
The snapshot also names the first framework group the top modal admits. It names
none for a modal without a group, such as a `Prompt` or a modal that a host opens
without `with_groups`, so a missing name does not say that no modal is open.

The mouse route starts at the requested node, as a click on it would. The
pointer's position plays no part, and hit testing and capture still choose the
real target. Key discovery asks each widget's `accepts_key` along the route. An
accepted key hides the after-widget bindings at that node and every binding
above it. An intent without an accepting consumer does not appear. Diagnostic
binding output uses the same registry and reports why records are active,
dormant, shadowed, blocked by the top modal, or unmatched.

`Canopy::explain_key` walks the same route without acting and returns an owned
`KeyRouteExplanation`. Each examined step records its node, its path, whether
the widget accepts the key, and the binding selected there as one `StepBinding`
of id, target kind, and phase. The outcome is a `RouteOutcome`: `Binding` or
`Menu` with a `RouteWinner`, `Widget`, `MenuDismiss`, or `Unhandled`.
A `RouteWinner` names the binding, its node and path, its target kind, and its
phase. The explanation is exact for the current state, but it is advisory: the
state can change before the key arrives, and routing asks each node again.
`available_bindings` projects its key results from the same analysis, so
discovery and explanation cannot disagree.

`Canopy::route_trace` records what routing actually did. Each entry has a
`RouteTraceKind`: `Start`, `BeforeWidgetBinding`, `OfferIntent`, `Widget`,
`AfterWidgetBinding`, `RunBinding`, `DefaultAction`, `Bubble`, `Handled`,
`Unhandled`, or `Notice`. An intent offer traces as `OfferIntent`, and a
`Notice` entry ends a route whose binding or widget handler failed with a
notice. Scripts name a kind in snake_case, such as `before_widget_binding`.

`Canopy::send_key_checked` analyzes the route, rejects a mismatched expectation
before delivery, then guards each normal route step and stops before an
unexpected consumer acts. A stopped key runs no widget and no binding, although
it can close a menu. The guard never selects a target from the stored
analysis.

One label names an input everywhere. `Mouse` writes the spec `parse_spec`
reads back, such as `Ctrl+LeftDown`, and it carries no space, so help can
separate several inputs with one.

Mouse events go to the capture node when capture is active; otherwise hit-
testing chooses the target. An open modal takes each mouse event outside its
region, with one exception. When a node inside the modal holds the capture, the
motion and the release go to that node, wherever the pointer is. A drag that
starts in a modal thus goes on outside it, and ends there. A press or a wheel
step outside the modal still does nothing.

Routing visits each admitted node from the target toward the root. At each node
a before-widget binding runs, or an accepted intent. Otherwise the widget gets
the input: a key when the widget accepts it, and a mouse event always. If the
widget declines, an after-widget binding runs, then the runtime applies the
input's default action. The first of these that acts ends the route; otherwise
the route continues to the parent. An ancestor binding runs only after every
descendant declines. The route stops at the modal owner and never applies a
default action outside the modal region. Paste and focus-change events take the
same route from the focus to the modal owner, offered to widgets only.

Canopy asks the terminal to mark each paste, so a paste arrives as one
`Event::Paste` and not as keys. It holds the whole text, and each line break in
it is `\n`. A paste runs no binding, no intent, and no accelerator of a row. It
also gives no answer to a question. A terminal without this mode still sends a
paste as keys. Each widget decides what it takes:

- A field of one line, such as an `Input`, the filter of a picker, or a prompt,
  takes the paste as one line, as `canopy_widgets::paste_line` gives it. The
  line breaks at the end of the paste drop out, and each other one is a space.
- An `Editor` takes the text with its line breaks. In vi mode it does so only in
  insert mode (see [the vi editor](vi.md)).
- A `Terminal` sends the text to its program, and marks it as a paste when the
  program asks for that.
- A widget that takes no text ignores the paste, and the route goes on to its
  parent. A paste that no widget takes does nothing.

A widget that reads typed text in `on_key` must also handle `Event::Paste` in
`on_event`. Otherwise its user cannot paste.

Wheel input is the only input with a default action. It scrolls the node by
the step that `event::mouse::Action::scroll_delta()` returns. The runtime
computes the clamped destination first. A step that cannot move declines, so
the wheel reaches the nearest ancestor that can move, and the node's pending
reveal survives. The route trace records each applied action as
`RouteTraceKind::DefaultAction`. Widgets that give the wheel another meaning, such
as a terminal that reports mouse input to its program, handle the event
themselves. A command that runs while an event is handled can take that event
as an injected `Event` or `MouseEvent` parameter.

A declarative binding whose command reports itself disabled consumes its input
without running it. The route stops there rather than offering the input to an
ancestor, so a control the user saw as unavailable cannot be acted on in its
place. Help and the command palette leave such a binding out, and
`canopy.available_bindings()` reports the reason in the `availability` of the
binding. Availability is read inside the event scope at dispatch, not taken from
the last rendered frame, and the route trace records the reason. An invoked
command's own failure, or an opaque script callback's, consumes the input and
becomes a notice, unless it is fatal; see [Notices](#notices).

Widget activation is a command like any other. `Button::activate` posts the
action of the button, and `button.default_bindings()` binds unmodified
`LeftDown`, `Enter`, and `Space` to it under `**/button/**/`, so a click anywhere
on a button resolves to it. The records are ordinary application bindings that a
configuration can replace or unbind. `root.default_bindings()` installs them.
Selector, Dropdown, Tabs, Columns, DiffView, TableReader, and TableView each have
such a script for their own keys, which a host calls. `nav.default_bindings()`,
which core registers, binds the keys of the navigation intents that all of them
share. A modal that admits only framework groups admits none of them, so a widget
used there ships activation in its own group, as `Answers` does.

A modal normally opens inside its owner. A modal in the overlay layer, a
child of the root that `Context::add_modal` adds hidden, may instead open
over any owner the current top modal admits, even an owner that is itself
modal, such as a question over a picker. Its route ends at the modal rather
than climbing to the root, closing the owner's scope closes it, and removing
the owner retires it, as for a nested modal.

`ViewContext::overlay_owner` returns the owner for an overlay modal that the
current node opens now: the node itself, or the open modal that refuses it. Help,
the command palette, the notice log, and the options panel use it, so each opens
over any modal and closes with that modal. A modal whose close is queued does not
count. An overlay that must wait for that close fails with `Error::ModalClosing`,
and can open in a later dispatch.

Root captures a help snapshot, and then opens a modal that admits
`HELP_BINDINGS`. The modal dims the main pane, and
the help overlay draws only its panel, so the dimmed application stays visible
around it. The modal admits only Root-owned help controls. Its close restores
the original focus when that node remains live.

The command palette opens the same way, with `PALETTE_BINDINGS` and with the
keyboard in its field. Root reads the commands before the modal opens: the
bindings of the help tree that run a command, and then the enabled commands with
a label that `ViewContext::command_availability` returns for the focus.
`CommandSpec::label` is absent when the author gave none. A stock widget gives
one only to a command that makes sense in every host. Each row holds the exact
node that takes its call. Enter queues the close of the modal and then posts the
call, so the command runs with the focus back, and can open a modal of its own.

Removing or replacing a subtree retires modals whose owner or modal widget
no longer belongs to the tree. Hiding a modal, or a node around it, closes it at
once, and so does an edit that moves it under a hidden node, because a modal that
nobody sees would still take every key. So a switch of tabs ends a dialog inside
the page that it leaves. A modal in the overlay layer still shows when its owner
is hidden, and stays open.

A close takes effect when the dispatch that queued it ends, but the modal reads
closed at once: `modal_is_open` is false while a close of it, or of an older
modal, waits in the queue. Closing is read from the queue, so a failure that
discards the close gives back an open modal. Opening a modal on the subtree or
region of a closing one fails with `Error::ModalClosing`, also from inside the
closing modal, because the close would end the new modal too. `modal_retired` is
true once the scope is gone. A widget whose modal can end without its own
close, such as one stacked on another modal, registers a wake handle with
`Context::wake_on_modal_close`: the core wakes it once when the scope's removal
commits, for a close, a retirement with an older modal, a hidden modal, or the
removal of its owner, and the widget reads `modal_retired` in its poll.

An owner records the one modal it opens in a `ModalSession`, with what the modal
is for. The session keeps the token and reads the state from the runtime. A
close that a failure discards therefore reads open again, and a modal that
another route ended reads closed. `ModalSession::open` returns an `Opened`:
`Now`, or `Already` while the session's modal is open, or `Closing` while a
queued close must commit first. After `Closing`, the owner tries again in a later
dispatch. `open_with` does the same through a function that opens the modal
itself, such as `Confirm::open`. `kind` and `close` return what an open modal is
for, and nothing for a modal that is closing or closed, so a second answer in one
dispatch has no effect.

A modal that closes returns the focus to its target, which is the node that had
the focus when the modal opened. `Context::focus_when_admitted` gives a node the
focus now, or makes it the target of the modal that refuses it, so a command
that runs inside a modal can choose where the keys go after it. With nested
modals, each keeps its own target. A close that ends several modals uses the
target of the oldest one. `ViewContext::returning_focus` returns the node that
has the focus once a node is admitted. `ViewContext::keeps_focus` answers for a
region: it is true when the focus is in the region, or comes back there as the
modal closes. `ViewContext::is_on_focus_path` reads the focus as it is now, which
is in the modal. So it is false for a pane that gets the focus back, and true for
a region that only holds the modal.

The close asks the target, and then its ancestors in turn. A node that takes
focus gets it. Any other node passes it to the descendant that its
`Widget::focus_target` names, or else to its first focusable descendant. The
widget answers at the close, so it can change its mind while the modal is open.
A target that was removed, replaced, or hidden falls back to its nearest
ancestor, and is no error. A dispatch that fails drops its queued close but
keeps the new target, so a command calls `focus_when_admitted` after the work
that can fail.

Key routing gives an open menu the next key before any widget sees it. It
closes the menu, then runs the binding that the key resolved to, if there is one.
`Setup::register_mode_hook` registers a function that runs against the root
context before a frame whenever the mode stack has changed. Root uses one to
list the keys of a menu in a panel that overlays the main pane, leaving out a
key whose command is disabled. The help modal covers that panel, and hides it
while help is open. A framework modal suspends menus; a scoped modal keeps a
menu opened inside it.
`Setup::register_binding_hook` does the same for the key that reaches an action,
which depends on the bindings, the mode stack, the focus, and the open modal. The
key hints use one.
`Setup::register_notice_hook` does the same for the notice log. Root uses one
to stack the live notices as toasts at the bottom right.

## Focus and Mouse Capture

Focus is `Option<NodeId>`. A valid focus node exists, is attached to the root,
is not hidden, and accepts focus. Removal, replacement, and detachment record
the same recovery candidates when they take the focused node out of the tree.
Recovery prefers the next focusable node after the subtree, then the previous
node, then a focusable ancestor, then the first focusable node.

The items of a `List` take the focus, and the selected item holds it while the
list has it. When the selected item goes, the next one that stays takes the
selection, or else the one before it, or else the first item, so a list with
items always has a selected one. When the last item goes, the list holds the
focus itself, so the keys bound on its path still work, and the first item that
arrives takes it. A list that does not have the focus takes none when its items
change or when its selection moves, also under a modal. A click on a row gives
the list the focus. An empty list takes the focus also when its items would
refuse it. The first such item that arrives moves the focus on to another node.

Structural changes check focus without views, because a node added or shown
since the last layout has none. A widget can focus such a node, for example in
`on_mount` or when it shows a page. Layout checks focus again after it publishes
views, and moves focus off a node that received no area.

Mouse capture is also `Option<NodeId>`. A valid capture node exists and is
attached to the root. Detaching or removing it clears capture.

Widgets define focusability. Directional focus depends on computed view
rectangles, so it depends on layout.

Hit testing finds the deepest visible node under the pointer. A widget whose
`accept_pointer` returns false is skipped, but its children are still tested,
so a pointer event over its empty area reaches the nodes beneath it. A
full-size overlay that only places its children, such as Root's toast layer,
uses this so it takes no click from what it covers. Focus, keys, and mouse
capture do not change.

## Scripting Ownership

Scripts share the runtime state used by native Rust code. A script callback may
touch the tree only while Canopy has installed an execution context for that
callback. Canopy must restore the context when the callback returns an error.

Script-owned IDs, function handles, and binding handles are runtime capabilities.
They remain valid only while the app, node, script host, and registry entry remain
alive.

MCP and live automation cross the event-loop boundary. TurnInput submitted from another
thread must marshal back to the UI thread before touching `Canopy` or `Core`.
`AutomationHandle::submit_eval` queues an `EvalRequest` and returns an `EvalTicket`.
Await its completion outside the UI thread. The queue applies bounded backpressure.

Only one top-level evaluation may be active. Another evaluation or module reload
receives `ScriptBusy`. Input and bounded native automation continue during parked
evaluations. A detached invocation holds no application, widget, or VM borrow
between polls. Each resumed segment restores its original script origin.

## Failure and Panic Policy

Public Canopy APIs report expected failures with `Result` or `Option`: invalid
node IDs, invalid tree edits, re-entrant widget access, script errors, command
errors, layout failures, render failures, and runloop misuse. Application code
returns its own failures, such as I/O errors, unwrapped as `Error::App`, whose
script kind is `app`.

### Notices

A failure is either a notice or fatal, and `Error::is_notice` is the one rule
that decides. A refused request and an application's own failure are notices,
and a broken invariant, a failure of the terminal, of layout, or of painting, a
timeout, and a cancellation are fatal:

- A refused request is `Error::Invalid`, `Error::NotFound`, a parse error, or
  the refusal of a context call, such as `Error::NodeNotFound`. An
  application's own failure is `Error::App`.
- A command that is refused before it runs is a notice. The failure of a
  command's own code, and of a widget access, takes the class of its source, so
  `Error::Internal` ends the run from a command too.
- An error that a script raises is a notice, unless its kind is `internal`,
  `timeout`, `script_cancelled`, or `script_busy`.

`Error::Internal` therefore reports only a state that cannot be right. A
failure that a user or a system can cause, such as a shell that does not start,
is `Error::Invalid` or `Error::App`.

The runtime applies the rule where input and background work fail: a binding's
command or callback, a widget's key, event, or intent handler, and a widget's
poll. It records a notice and keeps running. The failed input counts as
consumed, and the route trace ends with a `Notice` entry. A failed poll keeps
polling at the delay its last successful poll requested. A fatal failure still
returns from `Canopy::turn`, which ends the terminal run loop. A failure of a
mount, a frame hook, layout, or render ends the run whatever its class. A script
call is not input, so it raises every failure as a script error; a key that a
script sends is input, so a failure it causes is a notice.

The notice shows `Error::message`: the text of `Error::Invalid`,
`Error::Internal`, and `Error::App` alone, without the label of the error and
without the command or the widget access that it passed through. So write that
text for the user. `Error::NotFound` keeps its label, so its text only names the
thing: `not found: a dialog`. Code that puts one error in the text of
another calls `Error::message` too, because the `Display` of an error can start
with a label, such as `invalid:`.

The runtime records such a failure in the notice log as an error notice. The
log is one ring buffer of the newest 100 notices of every level: info, warning,
and error. `Canopy::notices` and Luau `canopy.notices()` return it, oldest
first, and `ViewContext::notice_log` reads it. A `Notice` holds a `NoticeId`,
the message, the level, the driver clock time of its latest post, its toast
duration, its repeat count, and, for a caught failure, a `Failure` with the
`ScriptErrorKind`, the `NoticeSource` (`Binding`, `Widget`, or `Poll`), and the
node when known. A post that matches the newest entry by level, message, and
failure joins it: the count rises and the time restarts.

A widget posts its own notices with `Context::notify(NoticePost)`. A post joins
the completion queue, so a dispatch that fails drops the notices it queued. The
queue drains in order and does not roll back, so a notice it applied stays when
a later posted call fails, and a command queues an outcome after the work it
reports. The queue refuses work while the tree removes a node, so `pre_remove`
and `on_unmount` cannot post. `Canopy::notify` posts at once, as a script does.

Every notice is a toast: it shows from its post until its duration ends,
whatever the input. Its level sets the default duration, longer for worse
news: two seconds for info, four for a warning, and six for an error. A post
can name another. At most four toasts show, and a newer toast ends the oldest
early. `Context::end_toast` ends one early too. The log keeps every notice that has stopped showing. The
driver clock alone decides whether a toast shows, so a headless run and a
`ManualClock` test see what a terminal shows.

A notice hook runs whenever the log or what shows changes, before the frame
after a post. Changes before one synchronization run each hook once. Root's
hook stacks the live toasts at the bottom right, one row above the bottom row,
newest lowest, with a blank row between them. Each toast is a card with an
edge in the color of its level. Its message wraps at 48 columns on at most
three lines, and the last line ends with a marker when the message does not
fit. When the cards do not all fit, the newest show, and a change of the size of
the layer chooses them again. An application that keeps a band at the bottom of
the window, such as a text editor, names it with `Root::set_toast_floor`, and
the stack rests just above the band while the band shows. The floor is a layout
bound:
`Context::set_layout_floor` raises the bottom padding of a node to clear the
rows from the top of another node down. After each layout pass, a node with a
floor reads the floor's published view, and a changed inset takes one more
pass, so the stack follows the band as it grows in the same frame. The
toast layer lets the pointer through, so only a toast's own box takes a click,
which ends that toast. The layer owns the poll that ends each toast on time.
While a modal is open, pointer routing admits only the modal, so a click on a
toast does nothing. Root's `toggle_notices` opens the notice log panel, which
lists the whole log, newest first, with each notice's age.

An anchor is the other layout bound. `Context::set_layout_anchor` places the
content of an overlay by another node, such as the list of a dropdown by its
field. The content lies below the anchor, or above it where only that side has
the room. It is as large as it measures, and at least as wide as the anchor. A
side with too little room cuts its height, and the content then scrolls. After
the floors, each layout places the content by the part of the anchor that shows,
and takes one more pass when a place changed. The content is centered while no
part of its anchor shows.

A failed command changes no structure. Its completion boundary drops the
removals, modal closes, and notices it queued, while changes to widget state
stand. A
command that closes a dialog and then does fallible work therefore does the
work first, so a failure leaves the dialog open and consistent.

Panics are for tests and impossible internal bugs. A panic in public library code
needs a clear invariant and a test around the surrounding behavior.

Do not hide internal errors behind harmless defaults. If layout cannot measure a
node, canvas computation cannot access a widget, or the runloop has consumed its
event receiver, return a typed error with enough context to debug the phase and
node.

## Desktop

`Context::copy` puts text, an image or a file on the clipboard. `Context::open_url`
opens a URL in the user's browser or mail program. Both act at once. Neither is
part of the tree, so an edit that rolls back or a dispatch that fails later does
not undo them, and a lifecycle hook can call them. Neither posts a notice of a
success: the caller names what it copied. A failure is an ordinary error that a
command returns.

Where a call goes depends on the run:

1. A `Desktop` that the application installs with `Setup::set_desktop` takes
   every call, in every launch mode, headless runs included. Its result is the
   result of the call.
2. Otherwise, when the run loop draws on a person's terminal, the stock service
   acts on the desktop.
3. Otherwise the call goes to the `DesktopLog` and succeeds. This is a test
   harness, a headless run, a gallery, and code that runs before the run loop.
   `Canopy::desktop_log` and Luau `canopy.desktop_log()` return the log. It keeps
   the newest 100 copies and the newest 100 URLs.

A run in a terminal that a test or a tool hosts takes the third way too. The
host sets the environment variable `CANOPY_LOG_DESKTOP`, and
`canopy_mcp::launch` then turns `RunOptions::desktop` off. An application that
calls `runloop` itself sets the option.

A `TableView` copies cells this way, and posts `canopy_widgets::copied_notice`,
which counts the lines of a text that has no name. So does the Markdown reader,
which also opens its web and mail links this way. A `Terminal` copies its
selection without a notice, and what its program copies with OSC 52 goes the
same way. No program in it can read the clipboard. The emulator is built without
a system clipboard of its own, so the OSC 52 of any program that `canopy-term`
hosts reaches no desktop either.

The stock service copies text to two places: to the terminal, as an OSC 52
write, and to the system clipboard. OSC 52 reaches the user's own clipboard over
SSH, but the terminal does not answer it. So a system clipboard that fails is
only a debug trace once the write is queued. Text over 74,994 bytes is more than
common terminals take, so it goes to the system clipboard alone, as an image
does, and then a failure is an error. The run loop writes the text after the
turn that copied it, before the frame and before an exit. One text waits at
most, and each copy replaces or clears it, because a clipboard holds one value.

For a file, pass `Clip::File` with an absolute path. The stock service
puts a native file reference on the system clipboard. Keep the file
available until paste. OSC 52 carries text only.

The stock service hands a URL to `/usr/bin/open` on macOS, and to `xdg-open` on
other systems, which finds the browser of the user, also from `$BROWSER`. It
starts that program in a session of its own, without a terminal and with its
standard streams on the null device. So the run loop never waits for a browser,
no output of one draws over the application, the browser outlives the
application, and a text browser cannot take the terminal. A program that is
missing is an error of the call. One that ends with a failure within 10 seconds
becomes an error notice, because the call has returned by then.

The stock service and the log refuse a URL that does not start with `http://`,
`https://`, or `mailto:`, and one that holds white space or a control character.
Every run refuses an image whose bytes do not match its size.
