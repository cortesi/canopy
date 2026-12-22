//! Base `canopy` scripting API declarations and native registration.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    future::poll_fn,
    iter,
    result::Result as StdResult,
    sync::{Arc, Mutex},
    time::Duration,
};

use ruau::{
    declaration::{FunctionSignature, Type},
    module::{self, Binding},
    vm::{
        AsyncHostContext, AsyncHostFunction, ContextMut, FromLua, FromLuaMulti, Function,
        HostArgCursor, HostReturn, MultiValue, NativeModule, RuntimeError, Scope, ScopedValue,
        StashedClosure, Table, async_host_fn,
    },
};

use super::{
    ArgValue, Canopy, ChangeOutcome, CommandSet, CoreContext, CoreViewContext, FocusScope, NodeId,
    PathFilter, RectI32, ReentrantCanopyGuard, Result, ScreenArea, ScreenTarget, ScriptCommandCall,
    ScriptMenu, available_bindings_to_arg, base_api, binding_id_arg, binding_info_to_arg,
    command_info_to_arg, commands, defs, desktop_log_to_arg, dispatch_command, dispatch_explicit,
    display_type, error, find_text, fixtures_to_arg, host_return, host_unit, host_value, inputmap,
    key, key_explanation_to_arg, luau_global_owner_name, menu_bindings_to_arg, mouse,
    node_handle_type, node_id_from_value, node_info_to_arg, node_list_to_arg, notices_to_arg,
    owned_truthy, rect_to_arg, ret_arg, route_trace_to_arg, screen_capture, screen_text,
    script_callback_label, script_journal_to_arg, snapshot_to_arg, userdata_clone,
    validate_node_handle, values_to_args, with_current_canopy,
};
use crate::{
    commands::{DeclRegistry, FromArgValue, ScriptEnum, ToArgValue, TypeNames},
    core::{context::matching_nodes, inputmap::IntentCatalog},
    input::{BindingId, BindingTarget, Event, KeyExpectation},
    render::Glyphs,
    runtime::{NoticeLevel, NoticePost},
    style::Color,
    tree::FocusDirection,
};

/// The native implementation behind one base API function.
enum Handler {
    /// A borrowed synchronous host function.
    Sync(HostHandler),
    /// A factory for an asynchronous host function.
    Async(fn() -> Box<dyn AsyncHostFunction>),
}

/// One native function exposed on the global `canopy` library table.
struct BaseFunction {
    /// Function name inside the `canopy` table.
    name: &'static str,
    /// Luau doc comment rendered above the declaration, when it adds semantics.
    docs: Option<&'static str>,
    /// Luau function type signature.
    signature: fn() -> FunctionSignature,
    /// Native host implementation.
    handler: Handler,
}

/// Native functions exposed on the `canopy` library table.
const CANOPY_FUNCTIONS: &[BaseFunction] = &[
    BaseFunction {
        name: "root",
        docs: None,
        signature: || FunctionSignature::new().ret(Type::named("NodeId")),
        handler: Handler::Sync(host_root),
    },
    BaseFunction {
        name: "focused",
        docs: Some("Return the currently focused node, or nil when nothing is focused."),
        signature: || FunctionSignature::new().ret(Type::named("NodeId").optional()),
        handler: Handler::Sync(host_focused),
    },
    BaseFunction {
        name: "node_info",
        docs: None,
        signature: || {
            FunctionSignature::new()
                .param(("id", Type::named("NodeId")))
                .ret(Type::named("NodeInfo"))
        },
        handler: Handler::Sync(host_node_info),
    },
    BaseFunction {
        name: "find_identity",
        docs: Some("Find an identity within an explicit scope, defaulting to root."),
        signature: || {
            FunctionSignature::new()
                .param(("key", Type::String))
                .param(("scope", Type::named("NodeId").optional()))
                .ret(Type::named("NodeId").optional())
        },
        handler: Handler::Sync(host_find_identity),
    },
    BaseFunction {
        name: "find_node",
        docs: Some("Find the first node whose path matches a canopy path pattern."),
        signature: || {
            FunctionSignature::new()
                .param(("pattern", Type::String))
                .ret(Type::named("NodeId").optional())
        },
        handler: Handler::Sync(host_find_node),
    },
    BaseFunction {
        name: "find_nodes",
        docs: Some("Find every node whose path matches a canopy path pattern."),
        signature: || {
            FunctionSignature::new()
                .param(("pattern", Type::String))
                .ret(Type::named("NodeId").array())
        },
        handler: Handler::Sync(host_find_nodes),
    },
    BaseFunction {
        name: "set_focus",
        docs: Some("Attempt to move focus directly to a node."),
        signature: || {
            FunctionSignature::new()
                .param(("id", Type::named("NodeId")))
                .ret(Type::Boolean)
        },
        handler: Handler::Sync(host_set_focus),
    },
    BaseFunction {
        name: "move_focus",
        docs: Some(
            "Move focus in a direction: `next` and `prev` follow focus order, and \
             the arrows follow screen geometry.",
        ),
        signature: || {
            FunctionSignature::new().param((
                "dir",
                Type::literals(["next", "prev", "up", "down", "left", "right"]),
            ))
        },
        handler: Handler::Sync(host_move_focus),
    },
    BaseFunction {
        name: "send_key",
        docs: Some(
            "Inject a key event using a canopy key spec string such as `ctrl-c` or `PageDown`.",
        ),
        signature: || FunctionSignature::new().param(("key", Type::String)),
        handler: Handler::Sync(host_send_key),
    },
    BaseFunction {
        name: "send_key_checked",
        docs: Some(
            "Send a key only when its analyzed route matches `expectation`. \
             An unexpected widget or binding stops the route before it acts, \
             with a divergence error.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("key", Type::String))
                .param(("expectation", Type::named("KeyExpectation")))
        },
        handler: Handler::Sync(host_send_key_checked),
    },
    BaseFunction {
        name: "send_text",
        docs: Some(
            "Type a text: send one key for each character, as `send_key` does. A line break is \
             Enter, and a tab is Tab. An error stops it, and the keys before it stay sent.",
        ),
        signature: || FunctionSignature::new().param(("text", Type::String)),
        handler: Handler::Sync(host_send_text),
    },
    BaseFunction {
        name: "send_paste",
        docs: Some("Paste a text into the focused widget in one event, as a terminal does."),
        signature: || FunctionSignature::new().param(("text", Type::String)),
        handler: Handler::Sync(host_send_paste),
    },
    BaseFunction {
        name: "send_mouse",
        docs: Some(
            "Prepare pending changes, then send one mouse input, such as `ctrl-LeftDown`, \
             `MiddleDrag`, `Moved`, or `ScrollUp`. The spec is one that a binding takes.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("spec", Type::named("MouseSpec")))
                .param(("at", Type::named("ScreenTarget")))
        },
        handler: Handler::Sync(host_send_mouse),
    },
    BaseFunction {
        name: "send_click",
        docs: Some(
            "Prepare pending changes, then press the left button and release it at the same cell.",
        ),
        signature: || FunctionSignature::new().param(("at", Type::named("ScreenTarget"))),
        handler: Handler::Sync(host_send_click),
    },
    BaseFunction {
        name: "send_drag",
        docs: Some(
            "Prepare pending changes, then press the left button at one place, drag to another, \
             and release there.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("from", Type::named("ScreenTarget")))
                .param(("to", Type::named("ScreenTarget")))
        },
        handler: Handler::Sync(host_send_drag),
    },
    BaseFunction {
        name: "call_exact",
        docs: Some("Call only the supplied node with positional arguments."),
        signature: || {
            FunctionSignature::new()
                .param(("node", Type::named("NodeId")))
                .param(("id", Type::String))
                .varargs(Type::Any)
                .ret(Type::Any)
        },
        handler: Handler::Sync(host_call_exact),
    },
    BaseFunction {
        name: "call_from",
        docs: Some("Search from the supplied node and call with positional arguments."),
        signature: || {
            FunctionSignature::new()
                .param(("node", Type::named("NodeId")))
                .param(("id", Type::String))
                .varargs(Type::Any)
                .ret(Type::Any)
        },
        handler: Handler::Sync(host_call_from),
    },
    BaseFunction {
        name: "call_focus",
        docs: Some("Resolve the focus at invocation time and call with positional arguments."),
        signature: || {
            FunctionSignature::new()
                .param(("id", Type::String))
                .varargs(Type::Any)
                .ret(Type::Any)
        },
        handler: Handler::Sync(host_call_focus),
    },
    BaseFunction {
        name: "call_named",
        docs: Some("Call with named fields. An omitted target searches from the script origin."),
        signature: || {
            FunctionSignature::new()
                .param(("id", Type::String))
                .param(("fields", Type::Any))
                .param(("target", Type::named("CommandTarget").optional()))
                .ret(Type::Any)
        },
        handler: Handler::Sync(host_call_named),
    },
    BaseFunction {
        name: "target",
        docs: Some(
            "Return the node an owner's command would dispatch to from the script origin, \
             or nil when none is mounted.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("owner", Type::String))
                .ret(Type::named("NodeId").optional())
        },
        handler: Handler::Sync(host_target),
    },
    BaseFunction {
        name: "bindings",
        docs: Some("Return the active binding table across all modes."),
        signature: || FunctionSignature::new().ret(Type::named("BindingInfo").array()),
        handler: Handler::Sync(host_bindings),
    },
    BaseFunction {
        name: "commands",
        docs: Some("Return structured metadata for all registered commands."),
        signature: || {
            FunctionSignature::new()
                .param(("target", Type::named("CommandTarget").optional()))
                .ret(Type::named("CommandInfo").array())
        },
        handler: Handler::Sync(host_commands),
    },
    BaseFunction {
        name: "input_count",
        docs: Some(
            "Return how many input events turns have dispatched from their input, such as a \
             terminal's. A host that sends keys through a terminal waits for the count to rise \
             by the keys it sent. Keys a script sends do not count.",
        ),
        signature: || FunctionSignature::new().ret(Type::Number),
        handler: Handler::Sync(host_input_count),
    },
    BaseFunction {
        name: "terminal_apc",
        docs: Some(
            "Queue an APC string, ESC _ payload ESC \\, to follow this turn's frame on the \
             terminal, and return whether a terminal will receive it. The payload is 1 to 256 \
             bytes of printable ASCII. A terminal that recognizes the string has read every \
             frame before it.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("payload", Type::String))
                .ret(Type::Boolean)
        },
        handler: Handler::Sync(host_terminal_apc),
    },
    BaseFunction {
        name: "mode",
        docs: Some("Return the newest active mode. The default mode is the empty string."),
        signature: || FunctionSignature::new().ret(Type::String),
        handler: Handler::Sync(host_mode),
    },
    BaseFunction {
        name: "enter_mode",
        docs: Some(
            "Make `mode` the newest active mode. A mode that is already active moves to the top. A menu that waits for its key stays newer, and the mode is the newest once the menu takes its key. An empty name is an error, and so is the name of the waiting menu.",
        ),
        signature: || FunctionSignature::new().param(("mode", Type::String)),
        handler: Handler::Sync(host_enter_mode),
    },
    BaseFunction {
        name: "leave_mode",
        docs: Some(
            "Remove `mode` from the active modes, wherever it is in the stack. Leaving a mode that is not active changes nothing. An empty name is an error, and so is the name of a menu that waits for its key.",
        ),
        signature: || FunctionSignature::new().param(("mode", Type::String)),
        handler: Handler::Sync(host_leave_mode),
    },
    BaseFunction {
        name: "active_modes",
        docs: Some("Return the active modes, newest first. The default mode is not listed."),
        signature: || FunctionSignature::new().ret(Type::String.array()),
        handler: Handler::Sync(host_active_modes),
    },
    BaseFunction {
        name: "menu",
        docs: Some(
            "Return an action that opens `mode` as a menu, which waits for one key. Help marks the bindings that open a menu, so they read apart from the bindings that act.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("mode", Type::String))
                .ret(Type::named("MenuAction"))
        },
        handler: Handler::Sync(host_menu),
    },
    BaseFunction {
        name: "set_cursor_look",
        docs: Some(
            "Replace parts of the look of a cursor role, such as cursor/vi/insert, in this theme and every later one.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("role", Type::String))
                .param(("look", Type::named("CursorLook")))
        },
        handler: Handler::Sync(host_set_cursor_look),
    },
    BaseFunction {
        name: "set_motion",
        docs: Some("Replace the given motion settings. Omitted fields keep their values."),
        signature: || FunctionSignature::new().param(("options", Type::named("MotionOptions"))),
        handler: Handler::Sync(host_set_motion),
    },
    BaseFunction {
        name: "glyphs",
        docs: Some(
            "Return the block mosaic characters that the terminal draws well: `full`, the \
             default, which adds the octants, sextants, bars, and smooth mosaics of Symbols \
             for Legacy Computing to the block elements, or `blocks`, the block elements \
             alone.",
        ),
        signature: || FunctionSignature::new().ret(glyphs_type()),
        handler: Handler::Sync(host_glyphs),
    },
    BaseFunction {
        name: "set_glyphs",
        docs: Some(
            "Set the block mosaic characters that the terminal draws well. Image views, font \
             banners, and big text choose their symbols from them, and the frame lays out again.",
        ),
        signature: || FunctionSignature::new().param(("glyphs", glyphs_type())),
        handler: Handler::Sync(host_set_glyphs),
    },
    BaseFunction {
        name: "snapshot",
        docs: Some("Return the last completed frame without running hooks or preparing a frame."),
        signature: || FunctionSignature::new().ret(Type::named("FrameSnapshot").optional()),
        handler: Handler::Sync(host_snapshot),
    },
    BaseFunction {
        name: "prepare",
        docs: Some(
            "Prepare and publish a frame from pending changes, after native mutation callbacks have returned.",
        ),
        signature: FunctionSignature::new,
        handler: Handler::Sync(host_prepare),
    },
    BaseFunction {
        name: "screen_text",
        docs: Some(
            "Prepare pending changes, then return the published frame's text, one line per \
             row. A node target crops to the part of its content rectangle that shows, and a \
             rect target crops to that screen rectangle.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("target", screen_area_type().optional()))
                .ret(Type::String)
        },
        handler: Handler::Sync(host_screen_text),
    },
    BaseFunction {
        name: "find_text",
        docs: Some(
            "Prepare pending changes, then return the cells of the first `text` by rows from \
             the top left, or nil when it does not show. A match lies in one row, and its case \
             counts. `within` limits the search to a rectangle, or to the part of a node's \
             content rectangle that shows. An empty text or a line break is an error.",
        ),
        signature: || search_signature().ret(Type::named("Rect").optional()),
        handler: Handler::Sync(host_find_text),
    },
    BaseFunction {
        name: "shows",
        docs: Some("Return whether `find_text` finds the text."),
        signature: || search_signature().ret(Type::Boolean),
        handler: Handler::Sync(host_shows),
    },
    BaseFunction {
        name: "capture",
        docs: Some(
            "Prepare pending changes, then return the published frame as styled text: its \
             size, its styles, and the runs of each row. Moving cells show their rest colors. \
             A screenshot renderer, such as the canopyctl gallery, draws a capture as an image.",
        ),
        signature: || FunctionSignature::new().ret(Type::named("ScreenCapture")),
        handler: Handler::Sync(host_capture),
    },
    BaseFunction {
        name: "route_trace",
        docs: Some("Return the most recent input route trace."),
        signature: || FunctionSignature::new().ret(Type::named("RouteTraceEntry").array()),
        handler: Handler::Sync(host_route_trace),
    },
    BaseFunction {
        name: "notices",
        docs: Some(
            "Return the notice log, oldest first: the newest 100 notices of every level. \
             Errors include the failures from input bindings, widget handlers, and polls \
             that the application reported and survived.",
        ),
        signature: || FunctionSignature::new().ret(Type::named("Notice").array()),
        handler: Handler::Sync(host_notices),
    },
    BaseFunction {
        name: "notify",
        docs: Some(
            "Post a notice, which shows as a toast for its duration: two seconds for info, \
             four for a warning, and six for an error, unless the options name another.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("message", Type::String))
                .param(("options", Type::named("NotifyOptions").optional()))
        },
        handler: Handler::Sync(host_notify),
    },
    BaseFunction {
        name: "desktop_log",
        docs: Some(
            "Return the texts copied and the URLs opened, oldest first, in a run that draws on \
             no person's terminal. Such a run leaves the clipboard and the browser alone.",
        ),
        signature: || FunctionSignature::new().ret(Type::named("DesktopLog")),
        handler: Handler::Sync(host_desktop_log),
    },
    BaseFunction {
        name: "diagnostic_dump",
        docs: Some("Return a diagnostic dump for a node, or the current script origin."),
        signature: || {
            FunctionSignature::new()
                .param(("id", Type::named("NodeId").optional()))
                .ret(Type::String)
        },
        handler: Handler::Sync(host_diagnostic_dump),
    },
    BaseFunction {
        name: "available_bindings",
        docs: Some(
            "Return effective key and mouse bindings for a node or the current focus. \
             The mouse route starts at that node, not at the pointer.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("id", Type::named("NodeId").optional()))
                .ret(Type::named("BindingSnapshot"))
        },
        handler: Handler::Sync(host_available_bindings),
    },
    BaseFunction {
        name: "menu_bindings",
        docs: Some(
            "Return the key bindings a menu would offer for a node or the current focus, \
             if it opened now. A menu that could not open now offers none.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("menu", Type::String))
                .param(("id", Type::named("NodeId").optional()))
                .ret(Type::named("AvailableBinding").array())
        },
        handler: Handler::Sync(host_menu_bindings),
    },
    BaseFunction {
        name: "explain_key",
        docs: Some(
            "Explain where a key would go for a node or the current focus, without \
             sending it. The result is advisory; route_trace reports what happened.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("key", Type::String))
                .param(("id", Type::named("NodeId").optional()))
                .ret(Type::named("KeyRouteExplanation"))
        },
        handler: Handler::Sync(host_explain_key),
    },
    BaseFunction {
        name: "key_for",
        docs: Some(
            "Return the label of a key that reaches a CommandCall or a registered intent \
             name from the current focus, or nil when no key does. An unregistered name is \
             an error. Hints and messages use this function to name keys that follow the \
             bindings.",
        ),
        signature: || {
            FunctionSignature::new()
                .param((
                    "action",
                    Type::union([Type::named("CommandCall"), Type::String]),
                ))
                .ret(Type::String.optional())
        },
        handler: Handler::Sync(host_key_for),
    },
    BaseFunction {
        name: "script_journal",
        docs: Some("Return recorded script evaluations for replay and diagnostics."),
        signature: || FunctionSignature::new().ret(Type::named("ScriptJournalEntry").array()),
        handler: Handler::Sync(host_script_journal),
    },
    BaseFunction {
        name: "api",
        docs: Some("Return the generated Luau API definition for this app."),
        signature: || FunctionSignature::new().ret(Type::String),
        handler: Handler::Sync(host_api),
    },
    BaseFunction {
        name: "bind",
        docs: Some(
            "Install the bindings that one table describes: one for each path and each key or \
             mouse spec. The whole table is validated before any binding installs. Returns the \
             binding ids in path order, and keys before mouse specs.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("binding", Type::named("Binding")))
                .ret(Type::Number.array())
        },
        handler: Handler::Sync(host_bind),
    },
    BaseFunction {
        name: "keymap",
        docs: Some(
            "Install a keymap: shared fields in the named part, and entries in the array part. \
             Every entry is validated before any binding installs. Returns the binding ids in the \
             order of the entries, of the paths, and of the keys and mouse specs.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("keymap", Type::named("Keymap")))
                .ret(Type::Number.array())
        },
        handler: Handler::Sync(host_keymap),
    },
    BaseFunction {
        name: "unbind",
        docs: Some(
            "Remove application bindings by id, one or an array as `bind` and `keymap` return it, \
             and return how many there were. The id of a framework binding is an error, and then \
             nothing is removed.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("ids", Type::union([Type::Number, Type::Number.array()])))
                .ret(Type::Number)
        },
        handler: Handler::Sync(host_unbind),
    },
    BaseFunction {
        name: "unbind_key",
        docs: Some(
            "Remove the application bindings of a key that the selector matches, and return how \
             many there were.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("key", Type::String))
                .param(("selector", Type::named("BindingSelector").optional()))
                .ret(Type::Number)
        },
        handler: Handler::Sync(host_unbind_key),
    },
    BaseFunction {
        name: "unbind_mouse",
        docs: Some(
            "Remove the application bindings of a mouse spec that the selector matches, and \
             return how many there were.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("mouse", Type::named("MouseSpec")))
                .param(("selector", Type::named("BindingSelector").optional()))
                .ret(Type::Number)
        },
        handler: Handler::Sync(host_unbind_mouse),
    },
    BaseFunction {
        name: "rebind",
        docs: Some(
            "Move the bindings of a key that the selector matches to another key, or to each key \
             of an array, and return the new binding ids. An array that contains the old key keeps \
             it. The bindings change nothing but their keys. It is an error when nothing matches \
             and when another binding of the same tier and path holds a new key, and an error \
             moves nothing. The Escape of a framework group stays where it is.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("from", Type::String))
                .param(("to", Type::union([Type::String, Type::String.array()])))
                .param(("selector", Type::named("RebindSelector").optional()))
                .ret(Type::Number.array())
        },
        handler: Handler::Sync(host_rebind),
    },
    BaseFunction {
        name: "clear_bindings",
        docs: Some(
            "Remove every application binding and clear the mode stack. Framework bindings stay.",
        ),
        signature: FunctionSignature::new,
        handler: Handler::Sync(host_clear_bindings),
    },
    BaseFunction {
        name: "default_config",
        docs: Some(
            "Run the default configuration of the application, which binds its default keys. \
             Call it first in `setup()`, and put your changes after it, because it binds a key \
             again that you moved or replaced. It is an error when the application registers no \
             default configuration.",
        ),
        signature: FunctionSignature::new,
        handler: Handler::Sync(host_default_config),
    },
    BaseFunction {
        name: "on_start",
        docs: Some("Register a callback that runs after the first live render."),
        signature: || {
            FunctionSignature::new().param(("handler", Type::func(FunctionSignature::new())))
        },
        handler: Handler::Sync(host_on_start),
    },
    BaseFunction {
        name: "log",
        docs: Some("Append a log line to the evaluation result."),
        signature: || FunctionSignature::new().param(("message", Type::Any)),
        handler: Handler::Sync(host_log),
    },
    BaseFunction {
        name: "assert",
        docs: None,
        signature: || {
            FunctionSignature::new()
                .param(("condition", Type::Boolean))
                .param(("message", Type::String.optional()))
        },
        handler: Handler::Sync(host_assert),
    },
    BaseFunction {
        name: "fixtures",
        docs: Some("List the registered fixtures."),
        signature: || FunctionSignature::new().ret(Type::named("FixtureInfo").array()),
        handler: Handler::Sync(host_fixtures),
    },
    BaseFunction {
        name: "advance",
        docs: Some(
            "Move the clock of the runtime forward by a number of milliseconds, so deadlines \
             within that time fall due at once: toasts end, polls run, and timed states \
             settle. Background work outside the runtime keeps its own time.",
        ),
        signature: || FunctionSignature::new().param(("ms", Type::Number)),
        handler: Handler::Sync(host_advance),
    },
    BaseFunction {
        name: "wait_for",
        docs: Some("Wait until a predicate returns a truthy value."),
        signature: || {
            FunctionSignature::new()
                .param((
                    "predicate",
                    Type::func(FunctionSignature::new().ret(Type::Boolean)),
                ))
                .param(("timeout_ms", Type::Number.optional()))
                .ret(Type::Boolean)
        },
        handler: Handler::Async(|| async_host_fn(wait_for_predicate)),
    },
];

/// The type of a [`ScreenArea`] argument.
fn screen_area_type() -> Type {
    Type::union([Type::named("Rect"), Type::named("NodeId")])
}

/// The parameters of `canopy.find_text` and `canopy.shows`.
fn search_signature() -> FunctionSignature {
    FunctionSignature::new()
        .param(("text", Type::String))
        .param(("within", screen_area_type().optional()))
}

/// Register the base `canopy` table and global helpers.
pub(super) fn register(builder: &mut module::Builder) {
    for function in CANOPY_FUNCTIONS {
        let mut binding = Binding::library("canopy", Type::func((function.signature)()));
        if let Some(docs) = function.docs {
            binding = binding.doc(docs);
        }
        match function.handler {
            Handler::Sync(handler) => {
                builder.borrowed_function(function.name, binding, handler);
            }
            Handler::Async(factory) => {
                builder.async_function(function.name, binding, Arc::from(factory()));
            }
        }
    }
}

/// Read one optional string field from a script options table.
fn optional_string_field<'s>(
    scope: &Scope<'s>,
    options: &Table<'s>,
    name: &str,
) -> StdResult<Option<String>, RuntimeError> {
    match options.get::<_, ScopedValue>(scope, name)? {
        ScopedValue::Nil => Ok(None),
        value => String::from_lua(value, scope).map(Some),
    }
}

/// Read the fields that every binding of one `owner` table shares, as one set
/// of options for each path. Each entry fills in the description.
fn shared_options<'s>(
    scope: &Scope<'s>,
    owner: &str,
    table: &Table<'s>,
) -> StdResult<Vec<inputmap::BindingOptions>, RuntimeError> {
    let field = |name: &str| optional_string_field(scope, table, name);
    let mode = field("mode")?.filter(|mode| !mode.is_empty());
    let tier = match (field("tier")?.as_deref(), mode) {
        (None, None) => inputmap::BindingTier::Default,
        (None, Some(mode)) => inputmap::BindingTier::Mode(mode),
        (Some("global"), None) => inputmap::BindingTier::Global,
        (Some("global"), Some(_)) => {
            return Err(RuntimeError::runtime(
                "binding tier 'global' cannot be combined with a named mode",
            ));
        }
        (Some(other), _) => {
            return Err(RuntimeError::runtime(format!(
                "unknown binding tier: {other}"
            )));
        }
    };
    let phase = match field("phase")?.as_deref() {
        None => None,
        Some(label) => Some(
            inputmap::BindingPhase::from_label(label)
                .ok_or_else(|| RuntimeError::runtime(format!("unknown binding phase: {label}")))?,
        ),
    };
    let show_in_help = table
        .get::<_, Option<bool>>(scope, "show_in_help")?
        .unwrap_or(true);
    let source = script_callback_label(scope);
    let mut paths = string_or_array(scope, table.get(scope, "path")?, &format!("{owner} `path`"))?;
    if paths.is_empty() {
        paths.push(String::new());
    }
    let mut shared = Vec::<inputmap::BindingOptions>::with_capacity(paths.len());
    for path in paths {
        let options = inputmap::BindingOptions {
            path: (!path.is_empty()).then(|| path.parse()).transpose()?,
            tier: tier.clone(),
            description: String::new(),
            show_in_help,
            source: Some(source.clone()),
            phase,
        };
        if shared
            .iter()
            .any(|other| other.path_filter() == options.path_filter())
        {
            return Err(RuntimeError::runtime(format!(
                "{owner} `path` lists `{path}` more than once"
            )));
        }
        shared.push(options);
    }
    Ok(shared)
}

/// Fields of a `BindingSelector`. A `RebindSelector` has `group` too.
const SELECTOR_FIELDS: [&str; 3] = ["mode", "path", "tier"];

/// Read a `BindingSelector` argument. Without one, it matches the bindings
/// outside every mode.
fn read_selector<'s>(
    scope: &Scope<'s>,
    args: &mut HostArgCursor<'_, 's>,
) -> StdResult<inputmap::BindingSelector, RuntimeError> {
    let Some(table) = args.optional::<Table<'_>>("selector")? else {
        return Ok(inputmap::BindingSelector::default());
    };
    option_fields(scope, &table, "binding selector", &SELECTOR_FIELDS)?;
    application_selector(scope, &table)
}

/// Read a `RebindSelector` argument, which selects application bindings as a
/// `BindingSelector` does, or the bindings of one framework group.
fn read_rebind_selector<'s>(
    scope: &Scope<'s>,
    args: &mut HostArgCursor<'_, 's>,
) -> StdResult<inputmap::BindingSelector, RuntimeError> {
    let Some(table) = args.optional::<Table<'_>>("selector")? else {
        return Ok(inputmap::BindingSelector::default());
    };
    option_fields(
        scope,
        &table,
        "rebind selector",
        &[&SELECTOR_FIELDS[..], &["group"]].concat(),
    )?;
    let selector = application_selector(scope, &table)?;
    let Some(name) = optional_string_field(scope, &table, "group")? else {
        return Ok(selector);
    };
    if selector.tier.is_some() {
        return Err(RuntimeError::runtime(
            "a rebind selector with a `group` takes no `mode` and no `tier`",
        ));
    }
    let group = with_current_canopy(scope, |canopy, _| {
        canopy.core.input_map.framework_group(&name)
    })
    .map_err(RuntimeError::from)?;
    Ok(inputmap::BindingSelector {
        tier: Some(inputmap::BindingTier::Framework(group)),
        ..selector
    })
}

/// Read the fields that select application bindings.
fn application_selector<'s>(
    scope: &Scope<'s>,
    table: &Table<'s>,
) -> StdResult<inputmap::BindingSelector, RuntimeError> {
    let field = |name: &str| optional_string_field(scope, table, name);
    let mode = field("mode")?.filter(|mode| !mode.is_empty());
    let tier = match (field("tier")?.as_deref(), mode) {
        (None, mode) => mode.map(inputmap::BindingTier::Mode),
        (Some(_), Some(_)) => {
            return Err(RuntimeError::runtime(
                "a binding selector takes `mode` or `tier`, not both",
            ));
        }
        (Some("global"), None) => Some(inputmap::BindingTier::Global),
        (Some("default"), None) => Some(inputmap::BindingTier::Default),
        (Some(other), None) => {
            return Err(RuntimeError::runtime(format!(
                "unknown binding tier: {other}"
            )));
        }
    };
    Ok(inputmap::BindingSelector {
        tier,
        path: field("path")?,
    })
}

/// Check that an options table has only known fields, and return them.
fn option_fields<'s>(
    scope: &Scope<'s>,
    table: &Table<'s>,
    owner: &str,
    known: &[&str],
) -> StdResult<Vec<(String, ScopedValue<'s>)>, RuntimeError> {
    let mut fields = Vec::new();
    for (key, value) in table.pairs(scope)? {
        let ScopedValue::String(_) = key else {
            return Err(RuntimeError::runtime(format!(
                "{owner} fields must be named"
            )));
        };
        let name = String::from_lua(key, scope)?;
        if !known.contains(&name.as_str()) {
            return Err(RuntimeError::runtime(format!(
                "{owner} has an unknown field `{name}`"
            )));
        }
        fields.push((name, value));
    }
    Ok(fields)
}

/// Read a string option value.
fn option_string<'s>(
    scope: &Scope<'s>,
    value: ScopedValue<'s>,
    owner: &str,
    name: &str,
) -> StdResult<String, RuntimeError> {
    match value {
        ScopedValue::String(_) => String::from_lua(value, scope),
        other => Err(RuntimeError::runtime(format!(
            "{owner} field `{name}` must be a string, got {}",
            other.type_name()
        ))),
    }
}

/// `canopy.set_cursor_look`: replace parts of a cursor role's look.
fn host_set_cursor_look<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    use crate::render::cursor::{CursorLookPatch, CursorMotion, CursorShape};

    const OWNER: &str = "cursor look";
    let mut args = HostArgCursor::new(scope, args);
    let role = args.required::<String>("role")?;
    let look = args.required::<Table<'_>>("look")?;
    let mut patch = CursorLookPatch::default();
    for (name, value) in option_fields(scope, &look, OWNER, &["shape", "color", "motion"])? {
        let text = option_string(scope, value, OWNER, &name)?;
        match (name.as_str(), text.as_str()) {
            ("shape", "block") => patch.shape = Some(CursorShape::Block),
            ("shape", "underline") => patch.shape = Some(CursorShape::Underline),
            ("motion", "steady") => patch.motion = Some(CursorMotion::Steady),
            ("motion", "blink") => patch.motion = Some(CursorMotion::BLINK),
            ("motion", "pulse") => patch.motion = Some(CursorMotion::PULSE),
            ("color", color) => {
                patch.color = Some(Color::from_hex(color).ok_or_else(|| {
                    RuntimeError::runtime(format!(
                        "cursor look color must be #rrggbb, got `{color}`"
                    ))
                })?);
            }
            (name, value) => {
                return Err(RuntimeError::runtime(format!(
                    "cursor look {name} has no value `{value}`"
                )));
            }
        }
    }
    host_unit(scope, |canopy, _| {
        canopy.set_cursor_look(&role, patch);
        Ok(())
    })
}

/// The names of the glyph settings.
fn glyphs_type() -> Type {
    Type::literals(Glyphs::VARIANTS.iter().map(|variant| variant.name))
}

/// `canopy.glyphs`: return the block mosaic characters the terminal draws.
fn host_glyphs<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_value(scope, |canopy, _| Ok(canopy.glyphs().to_arg_value()))
}

/// `canopy.set_glyphs`: set the block mosaic characters the terminal draws.
fn host_set_glyphs<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let name = args.required::<String>("glyphs")?;
    let glyphs = Glyphs::from_arg_value(&ArgValue::String(name))
        .map_err(|error| RuntimeError::runtime(error.at("glyphs").to_string()))?;
    host_unit(scope, |canopy, _| {
        canopy.set_glyphs(glyphs);
        Ok(())
    })
}

/// `canopy.set_motion`: replace the given motion settings.
fn host_set_motion<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    const OWNER: &str = "motion options";
    let mut args = HostArgCursor::new(scope, args);
    let options = args.required::<Table<'_>>("options")?;
    let fields = option_fields(
        scope,
        &options,
        OWNER,
        &["enabled", "max_fps", "idle_ms", "blink_ms"],
    )?;
    let number = |name: &str, value: ScopedValue<'s>| match value {
        ScopedValue::Number(_) => {
            let number = f64::from_lua(value, scope)?;
            if number.is_finite() && number >= 0.0 {
                Ok(number)
            } else {
                Err(RuntimeError::runtime(format!(
                    "{OWNER} field `{name}` must be a number of zero or more"
                )))
            }
        }
        other => Err(RuntimeError::runtime(format!(
            "{OWNER} field `{name}` must be a number, got {}",
            other.type_name()
        ))),
    };
    let mut enabled = None;
    let mut max_fps = None;
    let mut idle = None;
    let mut blink = None;
    // A pause too long for a duration saturates, and so never begins.
    let millis = |name: &str, value| -> StdResult<Duration, RuntimeError> {
        Ok(Duration::try_from_secs_f64(number(name, value)? / 1000.0).unwrap_or(Duration::MAX))
    };
    for (name, value) in fields {
        match name.as_str() {
            "enabled" => match value {
                ScopedValue::Boolean(on) => enabled = Some(on),
                other => {
                    return Err(RuntimeError::runtime(format!(
                        "{OWNER} field `enabled` must be a boolean, got {}",
                        other.type_name()
                    )));
                }
            },
            "max_fps" => {
                let fps = number(&name, value)?;
                if fps < 1.0 {
                    return Err(RuntimeError::runtime(format!(
                        "{OWNER} field `max_fps` must be at least 1"
                    )));
                }
                max_fps = Some(fps.min(f64::from(u32::MAX)) as u32);
            }
            "idle_ms" => idle = Some(millis(&name, value)?),
            _ => blink = Some(millis(&name, value)?),
        }
    }
    host_unit(scope, |canopy, _| {
        let mut settings = canopy.motion();
        settings.enabled = enabled.unwrap_or(settings.enabled);
        settings.max_fps = max_fps.unwrap_or(settings.max_fps);
        settings.idle_pause = idle.unwrap_or(settings.idle_pause);
        settings.blink_pause = blink.unwrap_or(settings.blink_pause);
        canopy.set_motion(settings);
        Ok(())
    })
}

/// Read a required node-id argument, validating the handle against the live
/// tree.
pub(super) fn read_node_id<'s>(
    scope: &Scope<'s>,
    args: &mut HostArgCursor<'_, 's>,
    name: &str,
) -> StdResult<NodeId, RuntimeError> {
    read_opt_node_id(scope, args)?
        .ok_or_else(|| RuntimeError::runtime(format!("argument `{name}` is required")))
}

/// Read an optional node-id argument, validating a present handle against the
/// live tree.
fn read_opt_node_id<'s>(
    scope: &Scope<'s>,
    args: &mut HostArgCursor<'_, 's>,
) -> StdResult<Option<NodeId>, RuntimeError> {
    match args.raw() {
        None | Some(ScopedValue::Nil) => Ok(None),
        Some(value) => live_node(scope, node_id_from_value(scope, value)?).map(Some),
    }
}

/// Return `node` when the live tree still holds it, the one check that every
/// node handle a script passes in takes.
fn live_node(scope: &Scope<'_>, node: NodeId) -> StdResult<NodeId, RuntimeError> {
    with_current_canopy(scope, |canopy, _| {
        validate_node_handle(&canopy.core, node).map(|()| node)
    })
    .map_err(RuntimeError::from)
}

/// Parsed arguments for `canopy.wait_for`.
struct WaitForArgs {
    /// Predicate closure to poll.
    predicate: StashedClosure,
    /// Optional timeout in milliseconds.
    timeout_ms: Option<u64>,
}

impl<'s> FromLuaMulti<'s> for WaitForArgs {
    fn from_lua_multi(values: MultiValue<'s>, scope: &Scope<'s>) -> StdResult<Self, RuntimeError> {
        let mut args = HostArgCursor::new(scope, values);
        let predicate = scope.stash_function(args.required::<Function<'_>>("predicate")?)?;
        let timeout_ms = args.optional::<u64>("timeout_ms")?;
        Ok(Self {
            predicate,
            timeout_ms,
        })
    }
}

/// Borrow the active Canopy context from a live scope.
fn canopy_context<'a, 's>(scope: &'a Scope<'s>) -> StdResult<ContextMut<'a, Canopy>, RuntimeError> {
    scope
        .context_mut::<Canopy>()
        .ok_or_else(|| RuntimeError::runtime("no active canopy context"))
}

/// Async implementation of `canopy.wait_for`: poll app state and the
/// predicate until it succeeds or times out.
async fn wait_for_predicate(
    ctx: AsyncHostContext,
    args: WaitForArgs,
) -> StdResult<HostReturn, RuntimeError> {
    let timeout_ms = args.timeout_ms;
    let observed = Arc::new(Mutex::new(None));
    let delivered = Arc::clone(&observed);
    ctx.scope(move |scope| {
        let canopy = canopy_context(scope)?;
        *delivered
            .lock()
            .map_err(|_| RuntimeError::runtime("wait state lock poisoned"))? =
            Some((canopy.publication_watch(), canopy.now()));
        Ok(())
    })
    .await?;
    let (watch, started) = observed
        .lock()
        .map_err(|_| RuntimeError::runtime("wait state lock poisoned"))?
        .take()
        .ok_or_else(|| RuntimeError::runtime("wait state was not delivered"))?;
    let deadline = timeout_ms
        .map(|timeout_ms| {
            started
                .checked_add(Duration::from_millis(timeout_ms))
                .ok_or_else(|| RuntimeError::runtime("wait timeout exceeds the clock range"))
        })
        .transpose()?;
    loop {
        // Capture before checking the predicate; poll_changed rechecks before
        // parking.
        let changes = watch.changes();
        let ready = match ctx.call_protected(&args.predicate, ()).await? {
            Ok(values) => owned_truthy(values.values.first()),
            Err(error) => {
                return Err(RuntimeError::runtime(format!(
                    "wait predicate failed: {}",
                    error.value().display_lua()
                )));
            }
        };
        if ready {
            return Ok(host_return(true));
        }
        if let (Some(deadline), Some(timeout_ms)) = (deadline, timeout_ms) {
            let expired = ctx
                .scope(move |scope| {
                    let canopy = canopy_context(scope)?;
                    Ok(canopy.now() >= deadline)
                })
                .await?;
            if expired {
                return Err(error::Error::ScriptTimeout { timeout_ms }.into());
            }
        }
        poll_fn(|cx| watch.poll_changed(changes, deadline, cx)).await;
    }
}

/// A plain-function canopy host handler.
type HostHandler =
    for<'s> fn(&Scope<'s>, MultiValue<'s>) -> StdResult<MultiValue<'s>, RuntimeError>;

/// Run an owner's default-bindings script inside the current live scope.
fn run_default_bindings_in_scope(scope: &Scope<'_>, owner: &str) -> Result<()> {
    let run = with_current_canopy(scope, |canopy, _| canopy.begin_default_bindings(owner))?;
    let result = run.host.execute_in_scope(scope, run.root_id, run.script_id);
    with_current_canopy(scope, |canopy, _| {
        canopy.end_nested_run(run, &result);
        Ok(())
    })?;
    result
}

/// `canopy.default_config`: run the default configuration of the application
/// inside the current live scope.
fn host_default_config<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let run = with_current_canopy(scope, |canopy, _| canopy.begin_default_config())?;
    let result = run.host.execute_in_scope(scope, run.root_id, run.script_id);
    with_current_canopy(scope, |canopy, _| {
        canopy.end_default_config(run, &result);
        Ok(())
    })?;
    result?;
    Ok(MultiValue::new())
}

/// Install a binding, replacing any binding with the same input selector.
fn install_binding(
    scope: &Scope<'_>,
    target: inputmap::BindingAction,
    input: inputmap::InputSpec,
    options: &inputmap::BindingOptions,
) -> StdResult<BindingId, RuntimeError> {
    with_current_canopy(scope, |canopy, _| {
        let (binding_id, removed) = canopy.core.input_map.bind(input, options.clone(), target)?;
        canopy.release_removed_bindings(removed);
        Ok(binding_id)
    })
    .map_err(RuntimeError::from)
}

/// Store a binding closure, install its binding, and release the closure if
/// installation fails.
fn install_function_binding<'s>(
    scope: &Scope<'s>,
    function: Function<'s>,
    input: inputmap::InputSpec,
    options: &inputmap::BindingOptions,
) -> StdResult<BindingId, RuntimeError> {
    let stashed = scope.stash_function(function)?;
    let function_id = with_current_canopy(scope, |canopy, _| {
        canopy.script.host.store_function(stashed)
    })
    .map_err(RuntimeError::from)?;
    install_binding(
        scope,
        inputmap::BindingAction::Script(function_id),
        input,
        options,
    )
    .inspect_err(|_| {
        with_current_canopy(scope, |canopy, _| {
            canopy.script.host.release_function(function_id);
            Ok(())
        })
        .ok();
    })
}

/// Parse a target selector and validate explicit node handles.
fn parse_command_target<'s>(
    scope: &Scope<'s>,
    value: Option<ScopedValue<'s>>,
) -> StdResult<commands::CommandTarget, RuntimeError> {
    let origin = with_current_canopy(scope, |_, origin| Ok(origin))?;
    let Some(value) = value.filter(|value| !matches!(value, ScopedValue::Nil)) else {
        return Ok(commands::CommandTarget::From(origin));
    };
    let ArgValue::Map(mut fields) =
        super::scoped_to_arg_value(scope, value).map_err(RuntimeError::runtime)?
    else {
        return Err(RuntimeError::runtime("command target must be a table"));
    };
    let kind = match fields.remove("kind") {
        Some(ArgValue::String(kind)) => kind,
        _ => return Err(RuntimeError::runtime("command target kind is required")),
    };
    let node = fields.remove("node");
    if !fields.is_empty() {
        return Err(RuntimeError::runtime("unknown command target field"));
    }
    match (kind.as_str(), node) {
        ("focus", None) => Ok(commands::CommandTarget::Focus),
        ("exact" | "from", Some(ArgValue::Node(node))) => {
            live_node(scope, node)?;
            Ok(if kind == "exact" {
                commands::CommandTarget::Exact(node)
            } else {
                commands::CommandTarget::From(node)
            })
        }
        _ => Err(RuntimeError::runtime(
            "target requires kind 'focus', or kind 'exact' or 'from' with a node",
        )),
    }
}

/// Dispatch the positional remainder of an explicit call.
fn host_positional_call<'s>(
    scope: &Scope<'s>,
    mut args: HostArgCursor<'_, 's>,
    target: commands::CommandTarget,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let name = args.required::<String>("id")?;
    let values = values_to_args(scope, iter::from_fn(|| args.raw()).collect())?;
    ret_arg(
        scope,
        &dispatch_explicit(
            scope,
            &name,
            target,
            commands::CommandArgs::Positional(values),
        )?,
    )
}

/// `canopy.call_exact`: dispatch only to the specified owner.
fn host_call_exact<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let node = read_node_id(scope, &mut args, "node")?;
    host_positional_call(scope, args, commands::CommandTarget::Exact(node))
}

/// `canopy.call_from`: dispatch relative to the supplied origin.
fn host_call_from<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let node = read_node_id(scope, &mut args, "node")?;
    host_positional_call(scope, args, commands::CommandTarget::From(node))
}

/// `canopy.call_focus`: resolve focus when invoked.
fn host_call_focus<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_positional_call(
        scope,
        HostArgCursor::new(scope, args),
        commands::CommandTarget::Focus,
    )
}

/// `canopy.call_named`: dispatch one explicit named-argument map.
fn host_call_named<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let name = args.required::<String>("id")?;
    let fields = args.required::<Table<'_>>("fields")?;
    let ArgValue::Map(fields) = super::scoped_to_arg_value(scope, ScopedValue::Table(fields))
        .map_err(RuntimeError::runtime)?
    else {
        return Err(RuntimeError::runtime("named fields must have string keys"));
    };
    let target = parse_command_target(scope, args.raw())?;
    if args.raw().is_some() {
        return Err(RuntimeError::runtime(
            "call_named accepts only id, fields, and target",
        ));
    }
    ret_arg(
        scope,
        &dispatch_explicit(scope, &name, target, commands::CommandArgs::Named(fields))?,
    )
}

/// `canopy.log`: append a log line to the evaluation diagnostics.
fn host_log<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let message = args.raw_or_nil().display(scope);
    tracing::info!("{message}");
    host_unit(scope, |canopy, _| {
        canopy.script.host.push_log(message);
        Ok(())
    })
}

/// `canopy.assert`: record an assertion and fail the script when false.
fn host_assert<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let condition = !matches!(
        args.raw_or_nil(),
        ScopedValue::Nil | ScopedValue::Boolean(false)
    );
    let message = match args.raw_or_nil() {
        ScopedValue::Nil => "assertion failed".to_string(),
        value => String::from_lua(value, scope)?,
    };
    with_current_canopy(scope, |canopy, _| {
        canopy
            .script
            .host
            .push_assertion(condition, message.clone());
        Ok(())
    })?;
    if condition {
        Ok(MultiValue::new())
    } else {
        Err(RuntimeError::runtime(message))
    }
}

/// `canopy.root`: return the root node id.
fn host_root<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_value(scope, |canopy, _| Ok(ArgValue::Node(canopy.core.root)))
}

/// `canopy.focused`: return the focused node id, or nil.
fn host_focused<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_value(scope, |canopy, _| {
        Ok(canopy
            .core
            .focus
            .map(ArgValue::Node)
            .unwrap_or(ArgValue::Null))
    })
}

/// `canopy.node_info`: return the `NodeInfo` record for a node.
fn host_node_info<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let node_id = read_node_id(scope, &mut args, "id")?;
    host_value(scope, |canopy, _| {
        node_info_to_arg(canopy, node_id).map(ArgValue::Map)
    })
}

/// `canopy.find_identity`: resolve a key independently of decorative ancestors.
fn host_find_identity<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let key = args.required::<String>("key")?;
    let requested_scope = read_opt_node_id(scope, &mut args)?;
    host_value(scope, |canopy, _| {
        canopy.with_root_view(|context| {
            Ok(context
                .find_identity(requested_scope.unwrap_or_else(|| context.root_id()), &key)?
                .map_or(ArgValue::Null, ArgValue::Node))
        })
    })
}

/// `canopy.find_node`: return the first node matching a path pattern.
fn host_find_node<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let pattern = args.required::<String>("pattern")?;
    host_value(scope, |canopy, _| {
        let filter = PathFilter::normalized(&pattern)?;
        let root_ctx = CoreViewContext::new(&canopy.core, canopy.core.root);
        Ok(matching_nodes(&root_ctx, &filter)
            .next()
            .map(ArgValue::Node)
            .unwrap_or(ArgValue::Null))
    })
}

/// `canopy.find_nodes`: return all nodes matching a path pattern.
fn host_find_nodes<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let pattern = args.required::<String>("pattern")?;
    host_value(scope, |canopy, _| {
        let root_ctx = CoreViewContext::new(&canopy.core, canopy.core.root);
        Ok(node_list_to_arg(root_ctx.find_nodes(&pattern)?))
    })
}

/// `canopy.set_focus`: focus a node, returning whether focus moved.
fn host_set_focus<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let node_id = read_node_id(scope, &mut args, "id")?;
    let focused = with_current_canopy(scope, |canopy, _| {
        let root_id = canopy.core.root;
        let mut ctx = CoreContext::new(&mut canopy.core, root_id);
        ctx.set_focus(node_id).map(ChangeOutcome::changed)
    })?;
    Ok(MultiValue::one(ScopedValue::Boolean(focused)))
}

/// `canopy.move_focus`: move focus in a direction.
fn host_move_focus<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let dir = args.required::<String>("dir")?;
    let dir = FocusDirection::from_arg_value(&ArgValue::String(dir))
        .map_err(|error| RuntimeError::runtime(error.at("dir").to_string()))?;
    host_unit(scope, |canopy, _| {
        let root_id = canopy.core.root;
        let mut ctx = CoreContext::new(&mut canopy.core, root_id);
        ctx.focus_move(FocusScope::Root, dir)?;
        Ok(())
    })
}

/// `canopy.send_key`: inject a key event.
fn host_send_key<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let key_spec = args.required::<String>("key")?;
    host_unit(scope, |canopy, _| {
        let key = key::Key::parse_spec(&key_spec)?;
        let _reentrant = ReentrantCanopyGuard::push(canopy);
        canopy.key(Some(scope), key)
    })
}

/// `canopy.send_key_checked`: inject a key only when its route is expected.
fn host_send_key_checked<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let key_spec = args.required::<String>("key")?;
    let expectation = args.required::<Table<'_>>("expectation")?;
    let expectation = parse_key_expectation(scope, ScopedValue::Table(expectation))?;
    host_unit(scope, |canopy, _| {
        let key = key::Key::parse_spec(&key_spec)?;
        let _reentrant = ReentrantCanopyGuard::push(canopy);
        canopy.key_checked(Some(scope), key, expectation)
    })
}

/// Parse one `KeyExpectation` table.
fn parse_key_expectation<'s>(
    scope: &Scope<'s>,
    value: ScopedValue<'s>,
) -> StdResult<KeyExpectation, RuntimeError> {
    let ArgValue::Map(mut fields) =
        super::scoped_to_arg_value(scope, value).map_err(RuntimeError::runtime)?
    else {
        return Err(RuntimeError::runtime("expectation must be a table"));
    };
    let kind = match fields.remove("kind") {
        Some(ArgValue::String(kind)) => kind,
        _ => return Err(RuntimeError::runtime("expectation kind is required")),
    };
    let expectation = match kind.as_str() {
        "widget" => match fields.remove("node") {
            Some(ArgValue::Node(node)) => KeyExpectation::Widget(node),
            _ => return Err(RuntimeError::runtime("widget expectation requires a node")),
        },
        "binding" => KeyExpectation::Binding(expectation_binding(&mut fields)?),
        "menu" => KeyExpectation::Menu(expectation_binding(&mut fields)?),
        "menu_dismiss" => KeyExpectation::MenuDismiss,
        "unhandled" => KeyExpectation::Unhandled,
        _ => return Err(RuntimeError::runtime("unknown expectation kind")),
    };
    if !fields.is_empty() {
        return Err(RuntimeError::runtime("unknown expectation field"));
    }
    if let KeyExpectation::Widget(node) = expectation {
        live_node(scope, node)?;
    }
    Ok(expectation)
}

/// Read the required binding identifier of one expectation.
fn expectation_binding(
    fields: &mut BTreeMap<String, ArgValue>,
) -> StdResult<BindingId, RuntimeError> {
    binding_id_from_arg(fields.remove("binding").as_ref())
}

/// Read a binding identifier that a script passes back. Luau holds it as a
/// number, which converts to a non-negative integer.
fn binding_id_from_arg(value: Option<&ArgValue>) -> StdResult<BindingId, RuntimeError> {
    match value {
        Some(ArgValue::UInt(id)) => Ok(BindingId::from_u64(*id)),
        Some(ArgValue::Int(id)) => u64::try_from(*id)
            .map(BindingId::from_u64)
            .map_err(|_| RuntimeError::runtime("a binding id must be a binding number")),
        _ => Err(RuntimeError::runtime(
            "a binding id must be a binding number",
        )),
    }
}

/// `canopy.send_text`: inject one key event for each character.
fn host_send_text<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let text = args.required::<String>("text")?;
    host_unit(scope, |canopy, _| {
        let _reentrant = ReentrantCanopyGuard::push(canopy);
        key::typed_keys(&text).try_for_each(|key| canopy.key(Some(scope), key))
    })
}

/// `canopy.send_paste`: inject one paste event.
fn host_send_paste<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let text = args.required::<String>("text")?;
    host_unit(scope, |canopy, _| canopy.event(&Event::Paste(text)))
}

/// Prepare pending changes, then send mouse inputs, each at its place. Every
/// place is read before the first input, so an input that moves a node does
/// not move the inputs after it.
fn send_mouse_inputs<'s>(
    scope: &Scope<'s>,
    inputs: &[(mouse::Mouse, ScreenTarget)],
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_unit(scope, |canopy, _| {
        canopy.prepare()?;
        let events = inputs
            .iter()
            .map(|(input, at)| {
                Ok(mouse::MouseEvent {
                    action: input.action,
                    button: input.button,
                    modifiers: input.modifiers,
                    location: at.cell(canopy)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let _reentrant = ReentrantCanopyGuard::push(canopy);
        events
            .into_iter()
            .try_for_each(|event| canopy.mouse(Some(scope), event))
    })
}

/// Return an input of the left button without modifiers.
fn left_button(action: mouse::Action) -> mouse::Mouse {
    mouse::Mouse {
        action,
        button: mouse::Button::Left,
        modifiers: key::Empty,
    }
}

/// `canopy.send_mouse`: inject one mouse event.
fn host_send_mouse<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let spec = args.required::<String>("spec")?;
    let at = args.required::<ScreenTarget>("at")?;
    let input = mouse::Mouse::parse_spec(&spec).map_err(error::Error::from)?;
    send_mouse_inputs(scope, &[(input, at)])
}

/// `canopy.send_click`: inject a left click.
fn host_send_click<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let at = HostArgCursor::new(scope, args).required::<ScreenTarget>("at")?;
    send_mouse_inputs(
        scope,
        &[mouse::Action::Down, mouse::Action::Up].map(|action| (left_button(action), at)),
    )
}

/// `canopy.send_drag`: press at one place, drag to another, and release.
fn host_send_drag<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let from = args.required::<ScreenTarget>("from")?;
    let to = args.required::<ScreenTarget>("to")?;
    send_mouse_inputs(
        scope,
        &[
            (left_button(mouse::Action::Down), from),
            (left_button(mouse::Action::Drag), to),
            (left_button(mouse::Action::Up), to),
        ],
    )
}

/// `canopy.bindings`: return the active binding table across all modes.
fn host_bindings<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_value(scope, |canopy, _| {
        Ok(ArgValue::Array(
            canopy
                .core
                .input_map
                .bindings()
                .iter()
                .map(binding_info_to_arg)
                .collect(),
        ))
    })
}

/// `canopy.commands`: return metadata for all registered commands.
fn host_commands<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let target = parse_command_target(scope, args.raw())?;
    if args.raw().is_some() {
        return Err(RuntimeError::runtime("commands accepts only a target"));
    }
    host_value(scope, |canopy, _| {
        let mut availability = canopy.command_availability(target)?;
        availability.sort_by_key(|item| item.spec.id.0);
        Ok(ArgValue::Array(
            availability.iter().map(command_info_to_arg).collect(),
        ))
    })
}

/// `canopy.target`: return the dispatch target for an owner.
fn host_target<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let owner = args.required::<String>("owner")?;
    host_value(scope, |canopy, node_id| {
        let resolver = commands::CommandResolver::for_target(
            &canopy.core,
            commands::CommandTarget::From(node_id),
        );
        Ok(resolver
            .resolve_owner(&owner)
            .map(commands::CommandResolution::target)
            .map_or(ArgValue::Null, ArgValue::Node))
    })
}

/// `canopy.mode`: return the newest active mode.
fn host_mode<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mode = with_current_canopy(scope, |canopy, _| Ok(canopy.mode().to_string()))?;
    Ok(MultiValue::one(ScopedValue::String(
        scope.create_string(&mode)?,
    )))
}

/// `canopy.input_count`: return how many input events turns have dispatched.
fn host_input_count<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let count = with_current_canopy(scope, |canopy, _| Ok(canopy.input_count()))?;
    Ok(MultiValue::one(ScopedValue::Number(count as f64)))
}

/// `canopy.terminal_apc`: queue an APC string to follow this turn's frame.
fn host_terminal_apc<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let payload = args.required::<String>("payload")?;
    let queued = with_current_canopy(scope, |canopy, _| canopy.queue_terminal_apc(&payload))?;
    Ok(MultiValue::one(ScopedValue::Boolean(queued)))
}

/// `canopy.enter_mode`: make a mode the newest active mode.
fn host_enter_mode<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let mode = args.required::<String>("mode")?;
    host_unit(scope, |canopy, _| canopy.enter_mode(&mode))
}

/// `canopy.leave_mode`: remove a mode from the active modes.
fn host_leave_mode<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let mode = args.required::<String>("mode")?;
    host_unit(scope, |canopy, _| canopy.leave_mode(&mode))
}

/// `canopy.active_modes`: return the active modes, newest first.
fn host_active_modes<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_value(scope, |canopy, _| {
        Ok(ArgValue::Array(
            canopy
                .active_modes()
                .into_iter()
                .map(|mode| ArgValue::String(mode.to_string()))
                .collect(),
        ))
    })
}

/// `canopy.menu`: an action that opens a mode as a menu.
fn host_menu<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let mode = args.required::<String>("mode")?;
    if mode.is_empty() {
        return Err(RuntimeError::runtime("a menu must name its mode"));
    }
    Ok(MultiValue::one(ScopedValue::Userdata(
        scope.create_userdata(ScriptMenu(mode))?,
    )))
}

/// A binding action read from a script: a stored target, or a callback the
/// host stores when the binding installs.
#[derive(Clone)]
enum ScriptAction<'s> {
    /// A command call, a menu, or a registered intent.
    Target(inputmap::BindingAction),
    /// A Luau function.
    Function(Function<'s>),
}

impl ScriptAction<'_> {
    /// Return the intent, when this action is one.
    fn intent(&self) -> Option<inputmap::Intent> {
        match self {
            Self::Target(target) => target.intent(),
            Self::Function(_) => None,
        }
    }
}

/// Return the intent that the application registered as `name`.
fn registered_intent(
    scope: &Scope<'_>,
    name: &str,
) -> StdResult<Option<inputmap::Intent>, RuntimeError> {
    with_current_canopy(scope, |canopy, _| {
        Ok(canopy.core.input_map.intents().resolve(name))
    })
    .map_err(RuntimeError::from)
}

/// Read the name of a registered intent from one script value.
fn read_intent<'s>(
    scope: &Scope<'s>,
    value: ScopedValue<'s>,
) -> StdResult<inputmap::Intent, RuntimeError> {
    let name = String::from_lua(value, scope)?;
    registered_intent(scope, &name)?.ok_or_else(|| {
        RuntimeError::runtime(format!(
            "intent `{name}` is not registered in this application"
        ))
    })
}

/// Convert one script value into a binding action: a `CommandCall`, a
/// `MenuAction`, a function, or an intent name. An error reads on from the
/// label of the entry that holds the value.
fn action_from_value<'s>(
    scope: &Scope<'s>,
    value: ScopedValue<'s>,
) -> StdResult<ScriptAction<'s>, RuntimeError> {
    if let Some(call) = userdata_clone::<ScriptCommandCall>(scope, &value) {
        return Ok(ScriptAction::Target(inputmap::BindingAction::Command(
            call.0,
        )));
    }
    if let Some(menu) = userdata_clone::<ScriptMenu>(scope, &value) {
        return Ok(ScriptAction::Target(inputmap::BindingAction::Menu(menu.0)));
    }
    match value {
        ScopedValue::Function(function) => Ok(ScriptAction::Function(function)),
        ScopedValue::String(_) => {
            let name = String::from_lua(value, scope)?;
            let intent = registered_intent(scope, &name)?.ok_or_else(|| {
                RuntimeError::runtime(format!("uses unregistered intent `{name}`"))
            })?;
            Ok(ScriptAction::Target(inputmap::BindingAction::Intent(
                intent,
            )))
        }
        other => Err(RuntimeError::runtime(format!(
            "`action` must be a CommandCall, a MenuAction, a function, or an intent name, got {}",
            other.type_name()
        ))),
    }
}

/// Install a binding for a script action.
fn install_action_binding<'s>(
    scope: &Scope<'s>,
    action: ScriptAction<'s>,
    input: inputmap::InputSpec,
    options: &inputmap::BindingOptions,
) -> StdResult<BindingId, RuntimeError> {
    match action {
        ScriptAction::Target(target) => install_binding(scope, target, input, options),
        ScriptAction::Function(function) => {
            install_function_binding(scope, function, input, options)
        }
    }
}

/// Return what help says of an action that its entry does not describe: the
/// first sentence of the command's documentation, or the text of the intent in
/// the catalog. A function, a menu, and a command without documentation have
/// none.
fn default_description(
    scope: &Scope<'_>,
    action: &ScriptAction<'_>,
) -> StdResult<Option<String>, RuntimeError> {
    let ScriptAction::Target(target) = action else {
        return Ok(None);
    };
    with_current_canopy(scope, |canopy, _| {
        Ok(match target {
            inputmap::BindingAction::Command(call) => canopy
                .core
                .commands
                .get(call.id.0)
                .and_then(commands::CommandSpec::summary),
            inputmap::BindingAction::Intent(intent) => canopy
                .core
                .input_map
                .intents()
                .description(*intent)
                .map(str::to_string),
            inputmap::BindingAction::Menu(_) | inputmap::BindingAction::Script(_) => None,
        })
    })
    .map_err(RuntimeError::from)
}

/// Fields that every binding of a keymap shares.
const SHARED_FIELDS: [&str; 5] = ["mode", "path", "phase", "tier", "show_in_help"];

/// Fields of a keymap entry. A `Binding` has these and the shared ones.
const ENTRY_FIELDS: [&str; 5] = ["key", "mouse", "description", "action", "show_in_help"];

/// One validated binding that a `bind` or `keymap` call will install.
struct PlannedBinding<'s> {
    /// Normalized input.
    input: inputmap::InputSpec,
    /// Complete binding options, including the entry description.
    options: inputmap::BindingOptions,
    /// Action shared by every binding of the entry.
    action: ScriptAction<'s>,
}

/// Read a field that is one string or an array of strings.
fn string_or_array<'s>(
    scope: &Scope<'s>,
    value: ScopedValue<'s>,
    context: &str,
) -> StdResult<Vec<String>, RuntimeError> {
    match value {
        ScopedValue::Nil => Ok(Vec::new()),
        ScopedValue::String(_) => Ok(vec![String::from_lua(value, scope)?]),
        ScopedValue::Table(table) => {
            let items = Vec::<ScopedValue<'_>>::from_lua(ScopedValue::Table(table), scope)
                .map_err(|_| {
                    RuntimeError::runtime(format!(
                        "{context} must be a string or an array of strings"
                    ))
                })?;
            if items.is_empty() {
                return Err(RuntimeError::runtime(format!(
                    "{context} is an empty array"
                )));
            }
            items
                .into_iter()
                .map(|item| {
                    String::from_lua(item, scope).map_err(|_| {
                        RuntimeError::runtime(format!(
                            "{context} must be a string or an array of strings"
                        ))
                    })
                })
                .collect()
        }
        other => Err(RuntimeError::runtime(format!(
            "{context} must be a string or an array of strings, got {}",
            other.type_name()
        ))),
    }
}

/// Return the dense entry array of a keymap table, and check the names of the
/// shared fields beside it.
fn keymap_entries<'s>(
    scope: &Scope<'s>,
    table: &Table<'s>,
) -> StdResult<Vec<Table<'s>>, RuntimeError> {
    let mut entries = Vec::new();
    for (key, value) in table.pairs(scope)? {
        match key {
            ScopedValue::String(_) => {
                let name = String::from_lua(key, scope)?;
                if !SHARED_FIELDS.contains(&name.as_str()) {
                    return Err(RuntimeError::runtime(format!(
                        "keymap has an unknown field `{name}`"
                    )));
                }
            }
            ScopedValue::Number(_) => {
                let index = i64::from_lua(key, scope)
                    .map_err(|_| RuntimeError::runtime("keymap entries must be a dense array"))?;
                let entry = match value {
                    ScopedValue::Table(entry) => entry,
                    other => {
                        return Err(RuntimeError::runtime(format!(
                            "keymap entry {index} must be a table, got {}",
                            other.type_name()
                        )));
                    }
                };
                entries.push((index, entry));
            }
            other => {
                return Err(RuntimeError::runtime(format!(
                    "keymap has a field with an unsupported key type {}",
                    other.type_name()
                )));
            }
        }
    }
    entries.sort_by_key(|(index, _)| *index);
    for (position, (index, _)) in entries.iter().enumerate() {
        if *index != i64::try_from(position + 1).unwrap_or(i64::MAX) {
            return Err(RuntimeError::runtime(
                "keymap entries must be a dense array",
            ));
        }
    }
    Ok(entries.into_iter().map(|(_, entry)| entry).collect())
}

/// Parse and validate one entry into its planned bindings: one for each set of
/// shared options and each input. `label` names the entry in an error, and
/// `seen` holds the inputs that the entries of the call bind.
fn plan_entry<'s>(
    scope: &Scope<'s>,
    label: &str,
    entry: &Table<'s>,
    shared: &[inputmap::BindingOptions],
    seen: &mut HashSet<inputmap::InputSpec>,
) -> StdResult<Vec<PlannedBinding<'s>>, RuntimeError> {
    let entry_error = |message: String| RuntimeError::runtime(format!("{label} {message}"));
    let specs = |field: &str| {
        string_or_array(
            scope,
            entry.get(scope, field)?,
            &format!("{label} `{field}`"),
        )
    };
    let mut inputs = Vec::new();
    for spec in specs("key")? {
        let key = key::Key::parse_spec(&spec)
            .map_err(|err| entry_error(format!("has an invalid key spec `{spec}`: {err}")))?;
        inputs.push(inputmap::InputSpec::Key(key).normalize());
    }
    for spec in specs("mouse")? {
        let mouse = mouse::Mouse::parse_spec(&spec)
            .map_err(|err| entry_error(format!("has an invalid mouse spec `{spec}`: {err}")))?;
        inputs.push(inputmap::InputSpec::Mouse(mouse).normalize());
    }
    if inputs.is_empty() {
        return Err(entry_error("has neither `key` nor `mouse`".to_string()));
    }
    if let Some(input) = inputs.iter().find(|input| !seen.insert(**input)) {
        return Err(entry_error(format!("binds `{input}` more than once")));
    }
    let action = match entry.get::<_, ScopedValue<'_>>(scope, "action")? {
        ScopedValue::Nil => return Err(entry_error("has no `action`".to_string())),
        value => action_from_value(scope, value).map_err(|err| entry_error(err.to_string()))?,
    };
    let description = match optional_string_field(scope, entry, "description")? {
        Some(description) => description,
        None => default_description(scope, &action)?
            .ok_or_else(|| entry_error("needs a `description`".to_string()))?,
    };
    let show_in_help = entry.get::<_, Option<bool>>(scope, "show_in_help")?;
    let mut planned = Vec::with_capacity(shared.len() * inputs.len());
    for shared in shared {
        let options = inputmap::BindingOptions {
            description: description.clone(),
            show_in_help: show_in_help.unwrap_or(shared.show_in_help),
            ..shared.clone()
        };
        for input in &inputs {
            inputmap::validate_application_binding(*input, &options, action.intent())
                .map_err(|err| entry_error(format!("is invalid: {err}")))?;
            planned.push(PlannedBinding {
                input: *input,
                options: options.clone(),
                action: action.clone(),
            });
        }
    }
    Ok(planned)
}

/// Install the bindings of a call, which are all valid, and return their ids
/// in order.
fn install_planned<'s>(
    scope: &Scope<'s>,
    planned: Vec<PlannedBinding<'s>>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut ids = Vec::with_capacity(planned.len());
    for binding in planned {
        let id = install_action_binding(scope, binding.action, binding.input, &binding.options)?;
        ids.push(binding_id_arg(id));
    }
    ret_arg(scope, &ArgValue::Array(ids))
}

/// `canopy.bind`: install the bindings of one table, which holds the shared
/// fields and the fields of one entry.
fn host_bind<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    const OWNER: &str = "binding";
    let mut args = HostArgCursor::new(scope, args);
    let table = args.required::<Table<'_>>(OWNER)?;
    option_fields(
        scope,
        &table,
        OWNER,
        &[SHARED_FIELDS, ENTRY_FIELDS].concat(),
    )?;
    let shared = shared_options(scope, OWNER, &table)?;
    let planned = plan_entry(scope, OWNER, &table, &shared, &mut HashSet::new())?;
    install_planned(scope, planned)
}

/// `canopy.keymap`: install many bindings that share one set of fields.
///
/// Every field and entry is validated before the first binding installs, so
/// a keymap with an error installs nothing.
fn host_keymap<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let table = args.required::<Table<'_>>("keymap")?;
    let entries = keymap_entries(scope, &table)?;
    let shared = shared_options(scope, "keymap", &table)?;
    let mut planned = Vec::new();
    let mut seen = HashSet::new();
    for (position, entry) in entries.iter().enumerate() {
        let label = format!("keymap entry {}", position + 1);
        option_fields(scope, entry, &label, &ENTRY_FIELDS)?;
        planned.extend(plan_entry(scope, &label, entry, &shared, &mut seen)?);
    }
    install_planned(scope, planned)
}

/// `canopy.unbind`: remove application bindings by id, one or an array.
fn host_unbind<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let ids = args.required::<ScopedValue<'_>>("ids")?;
    let ids = match super::scoped_to_arg_value(scope, ids).ok() {
        Some(ArgValue::Array(ids)) => ids
            .iter()
            .map(|id| binding_id_from_arg(Some(id)))
            .collect::<StdResult<Vec<_>, _>>()?,
        // An empty table does not say that it is an array.
        Some(ArgValue::Map(fields)) if fields.is_empty() => Vec::new(),
        id => vec![binding_id_from_arg(id.as_ref())?],
    };
    host_value(scope, |canopy, _| canopy.unbind(&ids).map(count_arg))
}

/// `canopy.unbind_key`: remove the key bindings that a selector matches.
fn host_unbind_key<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let key = args.required::<String>("key")?;
    let selector = read_selector(scope, &mut args)?;
    host_value(scope, |canopy, _| {
        let input = inputmap::InputSpec::Key(key::Key::parse_spec(&key)?);
        Ok(count_arg(canopy.unbind_input(input, &selector)))
    })
}

/// `canopy.unbind_mouse`: remove the mouse bindings that a selector matches.
fn host_unbind_mouse<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let mouse = args.required::<String>("mouse")?;
    let selector = read_selector(scope, &mut args)?;
    host_value(scope, |canopy, _| {
        let input = inputmap::InputSpec::Mouse(mouse::Mouse::parse_spec(&mouse)?);
        Ok(count_arg(canopy.unbind_input(input, &selector)))
    })
}

/// `canopy.rebind`: move the key bindings that a selector matches.
fn host_rebind<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let from = args.required::<String>("from")?;
    let to = args.required::<ScopedValue<'_>>("to")?;
    let to = string_or_array(scope, to, "`to`")?;
    let selector = read_rebind_selector(scope, &mut args)?;
    let source = script_callback_label(scope);
    host_value(scope, |canopy, _| {
        let from = key::Key::parse_spec(&from)?;
        let to = to
            .iter()
            .map(|spec| key::Key::parse_spec(spec))
            .collect::<StdResult<Vec<_>, _>>()?;
        let ids = canopy
            .core
            .input_map
            .rebind(from, &to, &selector, Some(&source))?;
        Ok(ArgValue::Array(
            ids.into_iter().map(binding_id_arg).collect(),
        ))
    })
}

/// Return the value that a count crosses to a script as.
fn count_arg(count: usize) -> ArgValue {
    ArgValue::UInt(count as u64)
}

/// `canopy.clear_bindings`: remove every application binding and clear the
/// mode stack.
fn host_clear_bindings<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_unit(scope, |canopy, _| {
        let _ = canopy.clear_bindings();
        Ok(())
    })
}

/// `canopy.snapshot`: copy the last publication into detached Luau records.
fn host_snapshot<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_value(scope, |canopy, _| {
        Ok(canopy
            .snapshot()
            .map(|frame| snapshot_to_arg(&frame))
            .unwrap_or(ArgValue::Null))
    })
}

/// `canopy.capture`: return the published frame as styled text.
fn host_capture<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_value(scope, |canopy, _| screen_capture(canopy))
}

/// `canopy.prepare`: explicitly prepare pending changes at a host-call
/// boundary.
fn host_prepare<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_unit(scope, |canopy, _| canopy.prepare())
}

/// `canopy.screen_text`: return the published frame's text, whole or
/// cropped to a node or a rect.
fn host_screen_text<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let target = HostArgCursor::new(scope, args).optional::<ScreenArea>("target")?;
    host_value(scope, |canopy, _| {
        screen_text(canopy, target).map(ArgValue::String)
    })
}

/// Read the arguments of a text search, and return the cells that it finds.
fn search_screen<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<Option<RectI32>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let text = args.required::<String>("text")?;
    let within = args.optional::<ScreenArea>("within")?;
    Ok(with_current_canopy(scope, |canopy, _| {
        find_text(canopy, &text, within)
    })?)
}

/// `canopy.find_text`: return the cells of the first match of a text.
fn host_find_text<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let found = search_screen(scope, args)?;
    ret_arg(scope, &found.map_or(ArgValue::Null, rect_to_arg))
}

/// `canopy.shows`: return whether a text is on the screen.
fn host_shows<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let found = search_screen(scope, args)?;
    ret_arg(scope, &ArgValue::Bool(found.is_some()))
}

/// `canopy.notices`: return the retained notices, oldest first.
fn host_notices<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_value(scope, |canopy, _| Ok(notices_to_arg(canopy)))
}

/// `canopy.desktop_log`: return the copies and URLs that no desktop took.
fn host_desktop_log<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_value(scope, |canopy, _| Ok(desktop_log_to_arg(canopy)))
}

/// `canopy.advance`: move the driver clock forward.
fn host_advance<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let ms = args.required::<f64>("ms")?;
    let duration = Duration::try_from_secs_f64(ms / 1000.0)
        .map_err(|_| RuntimeError::runtime(format!("advance takes a duration in ms, got {ms}")))?;
    host_unit(scope, |canopy, _| canopy.advance_clock(duration))
}

/// `canopy.notify`: post a notice to the log.
fn host_notify<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    const OWNER: &str = "notify options";
    let mut args = HostArgCursor::new(scope, args);
    let message = args.required::<String>("message")?;
    let mut level = NoticeLevel::Info;
    let mut duration = None;
    if let Some(options) = args.optional::<Table<'_>>("options")? {
        for (name, value) in option_fields(scope, &options, OWNER, &["level", "duration"])? {
            if name == "level" {
                let label = option_string(scope, value, OWNER, &name)?;
                level = NoticeLevel::from_label(&label).ok_or_else(|| {
                    RuntimeError::runtime(format!(
                        "{OWNER} field `level` must be info, warning, or error, got `{label}`"
                    ))
                })?;
            } else {
                let seconds = match value {
                    ScopedValue::Number(_) => f64::from_lua(value, scope)?,
                    other => {
                        return Err(RuntimeError::runtime(format!(
                            "{OWNER} field `duration` must be a number, got {}",
                            other.type_name()
                        )));
                    }
                };
                duration = Some(Duration::try_from_secs_f64(seconds).map_err(|_| {
                    RuntimeError::runtime(format!(
                        "{OWNER} field `duration` must be a number of seconds, got {seconds}"
                    ))
                })?);
            }
        }
    }
    // Without a duration of its own, the notice takes its level's.
    let mut post = NoticePost::new(level, message);
    if let Some(duration) = duration {
        post = post.with_duration(duration);
    }
    host_unit(scope, |canopy, _| {
        canopy.notify(post);
        Ok(())
    })
}

/// `canopy.route_trace`: return the most recent input route trace.
fn host_route_trace<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_value(scope, |canopy, _| Ok(route_trace_to_arg(canopy)))
}

/// `canopy.diagnostic_dump`: return a diagnostic dump for a node.
fn host_diagnostic_dump<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let requested = read_opt_node_id(scope, &mut args)?;
    let dump = with_current_canopy(scope, |canopy, node_id| {
        let target = requested.unwrap_or(node_id);
        Ok(canopy.diagnostic_dump(target))
    })?;
    Ok(MultiValue::one(ScopedValue::String(
        scope.create_string(&dump)?,
    )))
}

/// `canopy.available_bindings`: return effective key bindings.
fn host_available_bindings<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let requested = read_opt_node_id(scope, &mut args)?;
    host_value(scope, |canopy, _| {
        available_bindings_to_arg(canopy, requested)
    })
}

/// `canopy.menu_bindings`: return the key bindings a menu would offer.
fn host_menu_bindings<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let menu = args.required::<String>("menu")?;
    let requested = read_opt_node_id(scope, &mut args)?;
    host_value(scope, |canopy, _| {
        menu_bindings_to_arg(canopy, requested, &menu)
    })
}

/// `canopy.explain_key`: explain one prospective key route.
fn host_explain_key<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let key_spec = args.required::<String>("key")?;
    let requested = read_opt_node_id(scope, &mut args)?;
    host_value(scope, |canopy, _| {
        let key = key::Key::parse_spec(&key_spec)?;
        key_explanation_to_arg(canopy, requested, key)
    })
}

/// `canopy.key_for`: return the label of a key that reaches an action.
fn host_key_for<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let value = args
        .raw()
        .ok_or_else(|| RuntimeError::runtime("argument `action` is required"))?;
    let target = match userdata_clone::<ScriptCommandCall>(scope, &value) {
        Some(call) => BindingTarget::Command(call.0),
        None => BindingTarget::Intent(read_intent(scope, value)?),
    };
    host_value(scope, |canopy, _| {
        Ok(canopy
            .core
            .key_for(None, &target)?
            .map_or(ArgValue::Null, |key| ArgValue::String(key.label())))
    })
}

/// `canopy.script_journal`: return recorded script evaluations.
fn host_script_journal<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_value(scope, |canopy, _| Ok(script_journal_to_arg(canopy)))
}

/// `canopy.api`: return the generated Luau API definition.
fn host_api<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let api = with_current_canopy(scope, |canopy, _| canopy.script_api().map(str::to_string))?;
    Ok(MultiValue::one(ScopedValue::String(
        scope.create_string(&api)?,
    )))
}

/// `canopy.on_start`: register a callback to run after the first render.
fn host_on_start<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let function = args.required::<Function<'_>>("handler")?;
    let stashed = scope.stash_function(function)?;
    host_unit(scope, |canopy, _| {
        let function_id = canopy.script.host.store_function(stashed)?;
        canopy
            .script
            .host
            .state
            .borrow_mut()
            .on_start_hooks
            .push(function_id);
        Ok(())
    })
}

/// `canopy.fixtures`: list all registered fixtures.
fn host_fixtures<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_value(scope, |canopy, _| Ok(fixtures_to_arg(canopy)))
}

/// Build the declaration-coupled base Canopy module, and keep the names of its
/// types in `names`.
pub(super) fn build_base_module(
    names: &mut TypeNames,
    intents: &IntentCatalog,
) -> Result<Arc<dyn NativeModule>> {
    let mut builder = module::Builder::new("canopy");
    defs::register_framework_declarations(
        &mut DeclRegistry::native_module(&mut builder, names),
        intents,
    );
    for (name, host_type) in [
        ("NodeId", node_handle_type()),
        (
            "CommandCall",
            display_type::<ScriptCommandCall>("CommandCall"),
        ),
        ("MenuAction", display_type::<ScriptMenu>("MenuAction")),
    ] {
        names.reserve(name);
        builder.host_type(commands::declaration::Class::new(name), Arc::new(host_type));
    }
    base_api::register(&mut builder);
    builder.build().map_err(|error| {
        error::Error::script(format!("building base script module failed: {error}"))
    })
}

/// Luau global that holds the command constructors.
pub(super) const COMMAND_GLOBAL: &str = "command";

/// Build the `command` module: one constructor per node command, grouped by
/// owner, each returning a `CommandCall`.
///
/// The constructors of each owner live in a hidden table. A trusted source
/// value assembles the `command` global from those tables, so the rendered
/// declaration is one table of owner tables.
pub(super) fn build_command_module(
    names: &mut TypeNames,
    commands: &CommandSet,
) -> Result<Arc<dyn NativeModule>> {
    use commands::declaration::{Field, Type};

    let mut builder = module::Builder::new(COMMAND_GLOBAL);
    builder.extern_ty("CommandCall");
    let mut owner_fields = Vec::new();
    let mut inputs = Vec::new();
    for (owner, specs) in defs::owner_command_specs(commands, &BTreeSet::new()) {
        if specs.is_empty() {
            continue;
        }
        let global_name = luau_global_owner_name(&owner);
        if global_name == COMMAND_GLOBAL {
            return Err(error::Error::script(format!(
                "owner `{owner}` collides with the reserved `{COMMAND_GLOBAL}` global"
            )));
        }
        defs::register_extern_dependencies(&mut builder, names, &specs);
        let hidden = format!("{COMMAND_GLOBAL}.{global_name}");
        let mut fields = Vec::new();
        for spec in specs {
            let mut field = Field::new(spec.name, Type::func(defs::command_call_sig(spec)));
            if let Some(documentation) = defs::command_doc(spec) {
                field = field.doc(documentation);
            }
            fields.push(field);
            let checks = commands.checks(spec);
            builder.borrowed_function(
                spec.name,
                Binding::hidden(hidden.clone()),
                move |scope: &Scope<'_>, args: MultiValue<'_>| {
                    let values = values_to_args(scope, args.into_vec())?;
                    let args = commands::CommandArgs::Positional(values);
                    // The call has no target yet, so it is wrong only when
                    // no type takes its arguments.
                    if !checks.iter().any(|check| check(&args).is_ok()) {
                        (spec.check)(&args).map_err(error::Error::from)?;
                    }
                    let call = ScriptCommandCall(spec.call_with(args));
                    Ok(MultiValue::one(ScopedValue::Userdata(
                        scope.create_userdata(call)?,
                    )))
                },
            );
        }
        owner_fields.push(Field::new(global_name.clone(), Type::table(fields)));
        inputs.push((global_name, hidden));
    }
    let locals = inputs
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();
    let source = if locals.is_empty() {
        "return {}".to_string()
    } else {
        format!(
            "local {} = ...\nreturn {{ {} }}",
            locals.join(", "),
            locals
                .iter()
                .map(|name| format!("{name} = {name}"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    builder.source_value_with(
        COMMAND_GLOBAL,
        Binding::global(Type::table(owner_fields)).doc(
            "Command constructors, grouped by owner. Each constructor checks its arguments \
             and returns a CommandCall for use as a binding action.",
        ),
        source,
        inputs.into_iter().map(|(_, hidden)| hidden),
    );
    builder.build().map_err(|error| {
        error::Error::script(format!("building command script module failed: {error}"))
    })
}

/// Build declaration-coupled per-owner command modules for the surface.
pub(super) fn build_owner_modules(
    names: &mut TypeNames,
    commands: &CommandSet,
    default_binding_owners: &BTreeSet<String>,
) -> Result<Vec<Arc<dyn NativeModule>>> {
    let mut modules = Vec::new();
    for (owner, specs) in defs::owner_command_specs(commands, default_binding_owners) {
        let global_name = luau_global_owner_name(&owner);
        let mut builder = module::Builder::new(global_name.clone());
        defs::register_owner_dependencies(&mut builder, names, &specs);
        for spec in specs {
            let mut binding = Binding::library(
                global_name.clone(),
                commands::declaration::Type::func(defs::command_fn_sig(spec)),
            );
            if let Some(documentation) = defs::command_doc(spec) {
                binding = binding.doc(documentation);
            }
            builder.borrowed_function(
                spec.name,
                binding,
                move |scope: &Scope<'_>, args: MultiValue<'_>| {
                    let values = values_to_args(scope, args.into_vec())?;
                    let result = dispatch_command(scope, spec, values)?;
                    ret_arg(scope, &result)
                },
            );
        }
        if default_binding_owners.contains(&owner) {
            builder.borrowed_function(
                "default_bindings",
                Binding::library(
                    global_name,
                    commands::declaration::Type::func(
                        commands::declaration::FunctionSignature::new(),
                    ),
                )
                .doc("Register this widget's default bindings."),
                move |scope: &Scope<'_>, _args: MultiValue<'_>| {
                    run_default_bindings_in_scope(scope, &owner)?;
                    Ok(MultiValue::new())
                },
            );
        }
        modules.push(builder.build().map_err(|error| {
            error::Error::script(format!("building owner script module failed: {error}"))
        })?);
    }
    Ok(modules)
}
