//! Base `canopy` scripting API declarations and native registration.

use std::{
    collections::{BTreeSet, HashSet},
    future::poll_fn,
    result::Result as StdResult,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use ruau::{
    declaration::{Class, FunctionSignature, Type},
    module::{self, Binding},
    vm::{
        AsyncHostContext, AsyncHostFunction, ContextMut, FromLua, FromLuaMulti, Function,
        HostArgCursor, HostReturn, MultiValue, NativeModule, RuntimeError, RuntimeErrorKind, Scope,
        ScopedValue, StashedClosure, Table, async_host_fn,
    },
};

use super::{
    ArgValue, Canopy, ChangeOutcome, CommandSet, CoreContext, CoreViewContext, FocusScope, NodeId,
    PathFilter, RectI32, ReentrantCanopyGuard, Result, ScreenArea, ScreenTarget, ScriptCommandCall,
    ScriptMenu, base_api, commands, defs, dispatch_call, display_type, error, find_text,
    host_return, host_unit, host_value, inputmap, key, luau_global_owner_name, mouse,
    named_to_arg_value, node_handle_type, node_id_from_value, owned_truthy,
    records::{self, script_callback_label},
    ret_arg, screen_capture, screen_text, type_mismatch, userdata_clone, validate_node_handle,
    values_to_args, with_current_canopy,
};
use crate::{
    commands::{
        CommandError, CommandType, DeclRegistry, FromArgValue, ScriptEnum, ToArgValue, TypeNames,
    },
    core::{context::matching_nodes, inputmap::IntentCatalog},
    geom::Point,
    input::{BindingId, BindingTarget, Event, KeyExpectation},
    render::Glyphs,
    style::themes::Theme,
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
                .param(("node", Type::named("NodeId")))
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
                .param(("node", Type::named("NodeId")))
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
        name: "run",
        docs: Some(
            "Run a command call and return its result, or nil when the command returns nothing. \
             A node runs the call itself, hidden or not, and it is an error when it does not own \
             the command. `focus` finds the node from the focus, or from the root when nothing \
             has the focus. Without a target, the command finds its node from the script origin, \
             as its owner function does.",
        ),
        signature: || {
            FunctionSignature::new()
                .generic("T")
                .param(("call", defs::call_type(Type::named("T"))))
                .param(("target", call_target_type()))
                .ret(Type::named("T"))
        },
        handler: Handler::Sync(host_run),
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
        docs: Some(
            "Return metadata for the registered commands that scripts can call, each with the node \
             and the status that `run` would find for the same target.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("target", call_target_type()))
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
        docs: Some("Return the newest active mode, or nil when no mode is active."),
        signature: || FunctionSignature::new().ret(Type::String.optional()),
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
        name: "set_theme",
        docs: Some(
            "Switch to a stock theme. The styles and cursor looks of the application and its \
             widgets apply over it.",
        ),
        signature: || FunctionSignature::new().param(("theme", Theme::luau_ty())),
        handler: Handler::Sync(host_set_theme),
    },
    BaseFunction {
        name: "cursor_look",
        docs: Some(
            "Return the look of a cursor role in the current theme, as `set_cursor_look` takes \
             it, with every field set. A role without a look of its own has that of its parent \
             role.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("role", Type::String))
                .ret(Type::named("CursorLook"))
        },
        handler: Handler::Sync(host_cursor_look),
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
        name: "motion",
        docs: Some("Return the motion settings, as `set_motion` takes them, with every field set."),
        signature: || FunctionSignature::new().ret(Type::named("MotionOptions")),
        handler: Handler::Sync(host_motion),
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
        name: "frame_session",
        docs: Some("Return the current session policy, pitch and probe results without painting."),
        signature: || FunctionSignature::new().ret(Type::named("FrameSession")),
        handler: Handler::Sync(host_frame_session),
    },
    BaseFunction {
        name: "trace_frame_cell",
        docs: Some(
            "Request a normal paint and return the request number. Screen coordinates start at zero. Each new request replaces the previous one.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("x", Type::Number))
                .param(("y", Type::Number))
                .ret(Type::Number)
        },
        handler: Handler::Sync(host_trace_frame_cell),
    },
    BaseFunction {
        name: "frame_cell",
        docs: Some(
            "Read without painting. The status is pending until publication, ready for the matching frame, and stale after invalidation or replacement.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("request", Type::Number))
                .ret(Type::named("FrameCellTrace"))
        },
        handler: Handler::Sync(host_frame_cell),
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
             row. `within` crops it to a rectangle, or to the part of a node's content \
             rectangle that shows.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("within", screen_area_type().optional()))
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
            "Prepare pending changes, then return the frame with its border runs, \
             size, its styles, and the runs of each row. Moving cells show their rest colors. \
             A screenshot renderer draws a capture as an image.",
        ),
        signature: || FunctionSignature::new().ret(Type::named("ScreenCapture")),
        handler: Handler::Sync(host_capture),
    },
    BaseFunction {
        name: "shot",
        docs: Some(
            "Prepare pending changes, then record a capture of the published frame in the \
             output of the evaluation, which its report returns as `shots`. The canopyctl \
             gallery draws the shots of its scripts, and names each image after its `id`. A \
             script that fails keeps the shots that it took. It is an error outside an \
             evaluation, such as in a startup script, and past 256 shots.",
        ),
        signature: || {
            FunctionSignature::new()
                .param(("id", Type::String))
                .param(("options", Type::named("ShotOptions").optional()))
        },
        handler: Handler::Sync(host_shot),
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
             no person's terminal. Such a run leaves the clipboard and the browser alone. Each \
             list keeps its newest 100 entries.",
        ),
        signature: || FunctionSignature::new().ret(Type::named("DesktopLog")),
        handler: Handler::Sync(host_desktop_log),
    },
    BaseFunction {
        name: "diagnostic_dump",
        docs: Some("Return a diagnostic dump for a node, or the current script origin."),
        signature: || {
            FunctionSignature::new()
                .param(("node", Type::named("NodeId").optional()))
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
                .param(("node", Type::named("NodeId").optional()))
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
                .param(("node", Type::named("NodeId").optional()))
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
                .param(("node", Type::named("NodeId").optional()))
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
        docs: Some(
            "Register a callback that runs once, after the layout of the next frame and before \
             the frame is painted and published.",
        ),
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
        name: "apply_fixture",
        docs: Some(
            "Apply a registered fixture to the running app. A node handle from before it may be \
             stale after it. A fixture that evaluates a script fails here with `script_busy`, \
             and what it did stays. An unknown name is an error that lists the names.",
        ),
        signature: || FunctionSignature::new().param(("name", Type::String)),
        handler: Handler::Sync(host_apply_fixture),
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
        docs: Some(
            "Wait until a predicate returns a truthy value. A wait that times out, or that the \
             time limit of the evaluation ends, is an error that names the line of the call. An \
             error that the predicate raises passes through the call as it is.",
        ),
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

/// The type of the optional target of `canopy.run` and `canopy.commands`.
fn call_target_type() -> Type {
    Type::union([Type::named("NodeId"), Type::literals(["focus"])]).optional()
}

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
            inputmap::BindingPhase::from_name(label)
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

/// Decode the next argument through its record or enum. An error names the
/// argument, and the place within it that the error is about.
fn decode_arg<'s, T: FromArgValue>(
    scope: &Scope<'s>,
    args: &mut HostArgCursor<'_, 's>,
    name: &str,
) -> StdResult<T, RuntimeError> {
    let value = args.raw_or_nil();
    let absent = matches!(value, ScopedValue::Nil);
    let value = named_to_arg_value(scope, value, name).map_err(RuntimeError::runtime)?;
    T::from_arg_value(&value).map_err(|error| {
        if absent {
            RuntimeError::runtime(format!("argument `{name}` is required"))
        } else {
            arg_error(name, error)
        }
    })
}

/// Return the error of a script for `error`, which is about the argument
/// `name`.
fn arg_error(name: &str, error: CommandError) -> RuntimeError {
    error::Error::from(error.at(name)).into()
}

/// `canopy.set_theme`: switch to a stock theme.
fn host_set_theme<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let theme = decode_arg::<Theme>(scope, &mut args, "theme")?;
    host_unit(scope, |canopy, _| {
        canopy.set_theme(theme.palette());
        Ok(())
    })
}

/// `canopy.cursor_look`: return the resolved look of a cursor role.
fn host_cursor_look<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let role = HostArgCursor::new(scope, args).required::<String>("role")?;
    host_value(scope, |canopy, _| {
        let look = canopy.cursor_looks().resolve(&role);
        Ok(records::CursorLook::from(look))
    })
}

/// `canopy.set_cursor_look`: replace parts of a cursor role's look.
fn host_set_cursor_look<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let role = args.required::<String>("role")?;
    let look = decode_arg::<records::CursorLook>(scope, &mut args, "look")?;
    let patch = look.patch().map_err(|error| arg_error("look", error))?;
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
    host_value(scope, |canopy, _| Ok(canopy.glyphs()))
}

/// `canopy.set_glyphs`: set the block mosaic characters the terminal draws.
fn host_set_glyphs<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let glyphs = decode_arg::<Glyphs>(scope, &mut args, "glyphs")?;
    host_unit(scope, |canopy, _| {
        canopy.set_glyphs(glyphs);
        Ok(())
    })
}

/// `canopy.motion`: return the motion settings.
fn host_motion<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_value(scope, |canopy, _| {
        Ok(records::MotionOptions::from(canopy.motion()))
    })
}

/// `canopy.set_motion`: replace the given motion settings.
fn host_set_motion<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let options = decode_arg::<records::MotionOptions>(scope, &mut args, "options")?;
    host_unit(scope, |canopy, _| {
        let settings = options
            .replace(canopy.motion())
            .map_err(|error| error.at("options"))?;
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

/// Most calls that the place of a wait names: the call of `canopy.wait_for`,
/// and the calls of the helpers around it.
const WAIT_CALLS: usize = 8;

/// One call of `canopy.wait_for`, which the application keeps while its
/// evaluation runs.
pub struct Wait {
    /// Lines of the call and of the calls that led to it, innermost first, or
    /// `None` for a script without line information.
    pub(crate) place: Option<String>,
    /// Whether the call returned. One that the end of its evaluation stops
    /// never does.
    over: AtomicBool,
}

impl Wait {
    /// Record the call that the host function serves now.
    fn at_call(scope: &Scope<'_>) -> Self {
        let calls: Vec<String> = (0..WAIT_CALLS)
            .map_while(|level| scope.caller_location(level))
            .map(|at| format!("{}:{}", at.chunk_name, at.line))
            .collect();
        Self {
            place: (!calls.is_empty()).then(|| calls.join(", called from ")),
            over: AtomicBool::new(false),
        }
    }

    /// Return whether the call returned.
    pub(crate) fn is_over(&self) -> bool {
        self.over.load(Ordering::Relaxed)
    }
}

/// Parsed arguments for `canopy.wait_for`.
struct WaitForArgs {
    /// Predicate closure to poll.
    predicate: StashedClosure,
    /// Optional timeout in milliseconds.
    timeout_ms: Option<u64>,
    /// The call itself.
    wait: Arc<Wait>,
}

impl<'s> FromLuaMulti<'s> for WaitForArgs {
    fn from_lua_multi(values: MultiValue<'s>, scope: &Scope<'s>) -> StdResult<Self, RuntimeError> {
        let mut args = HostArgCursor::new(scope, values);
        let predicate = scope.stash_function(args.required::<Function<'_>>("predicate")?)?;
        let timeout_ms = args.optional::<u64>("timeout_ms")?;
        Ok(Self {
            predicate,
            timeout_ms,
            wait: Arc::new(Wait::at_call(scope)),
        })
    }
}

/// Borrow the active Canopy context from a live scope.
fn canopy_context<'a, 's>(scope: &'a Scope<'s>) -> StdResult<ContextMut<'a, Canopy>, RuntimeError> {
    scope
        .context_mut::<Canopy>()
        .ok_or_else(|| RuntimeError::runtime("no active canopy context"))
}

/// Async implementation of `canopy.wait_for`.
async fn wait_for_predicate(
    ctx: AsyncHostContext,
    args: WaitForArgs,
) -> StdResult<HostReturn, RuntimeError> {
    let result = poll_predicate(&ctx, &args).await;
    // A predicate that runs when the evaluation ends still waits.
    let stopped = result.as_ref().is_err_and(|error| {
        matches!(
            error.kind(),
            RuntimeErrorKind::Cancelled | RuntimeErrorKind::Deadline
        )
    });
    args.wait.over.store(!stopped, Ordering::Relaxed);
    result
}

/// Poll app state and the predicate until it succeeds, fails, or times out. An
/// error of the predicate keeps its value, its kind, and its traceback.
async fn poll_predicate(
    ctx: &AsyncHostContext,
    args: &WaitForArgs,
) -> StdResult<HostReturn, RuntimeError> {
    let timeout_ms = args.timeout_ms;
    let observed = Arc::new(Mutex::new(None));
    let delivered = Arc::clone(&observed);
    let wait = Arc::clone(&args.wait);
    ctx.scope(move |scope| {
        let mut canopy = canopy_context(scope)?;
        canopy.script.begin_wait(wait);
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
            Err(error) => return Err(RuntimeError::rethrow(error)),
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
                return Err(error::Error::ScriptTimeout {
                    timeout_ms,
                    waited_at: args.wait.place.clone(),
                }
                .into());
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

/// Read the optional target of a command call: a node, which must be live, or
/// the word `focus`. Without one, the call searches from the script origin.
fn read_call_target<'s>(
    scope: &Scope<'s>,
    args: &mut HostArgCursor<'_, 's>,
) -> StdResult<commands::CommandTarget, RuntimeError> {
    let value = args.raw_or_nil();
    if let Some(node) = userdata_clone::<NodeId>(scope, &value) {
        return live_node(scope, node).map(commands::CommandTarget::Exact);
    }
    match value {
        ScopedValue::Nil => Ok(with_current_canopy(scope, |_, origin| {
            Ok(commands::CommandTarget::From(origin))
        })?),
        ScopedValue::String(word) if scope.string_bytes(word)? == b"focus" => {
            Ok(commands::CommandTarget::Focus)
        }
        _ => Err(RuntimeError::runtime("target must be a node or \"focus\"")),
    }
}

/// `canopy.run`: run a command call on a target.
fn host_run<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let value = args.raw_or_nil();
    let ScriptCommandCall(call) = userdata_clone(scope, &value)
        .ok_or_else(|| type_mismatch("CommandCall", value.type_name()))?;
    let target = read_call_target(scope, &mut args)?;
    ret_arg(scope, &dispatch_call(scope, &call.with_target(target))?)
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
    let node_id = read_node_id(scope, &mut args, "node")?;
    host_value(scope, |canopy, _| records::node_info(canopy, node_id))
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
        root_ctx.find_nodes(&pattern)
    })
}

/// `canopy.set_focus`: focus a node, returning whether focus moved.
fn host_set_focus<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let node_id = read_node_id(scope, &mut args, "node")?;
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
    let dir = decode_arg::<FocusDirection>(scope, &mut args, "dir")?;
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
    let expectation = decode_arg::<records::KeyExpectation>(scope, &mut args, "expectation")?;
    let expectation = expectation
        .read()
        .map_err(|error| arg_error("expectation", error))?;
    if let KeyExpectation::Widget(node) = expectation {
        live_node(scope, node)?;
    }
    host_unit(scope, |canopy, _| {
        let key = key::Key::parse_spec(&key_spec)?;
        let _reentrant = ReentrantCanopyGuard::push(canopy);
        canopy.key_checked(Some(scope), key, expectation)
    })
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
    host_unit(scope, |canopy, _| canopy.event(&Event::paste(&text)))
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
                    offset: None,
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
        let bindings = canopy.core.input_map.bindings();
        Ok(bindings
            .iter()
            .map(records::BindingInfo::from)
            .collect::<Vec<_>>())
    })
}

/// `canopy.commands`: return metadata for the registered commands that are not
/// hidden, with what `canopy.run` would find for each.
fn host_commands<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let target = read_call_target(scope, &mut args)?;
    host_value(scope, |canopy, _| {
        let mut availability = canopy.command_availability(target)?;
        availability.retain(|item| !item.spec.hidden);
        availability.sort_by_key(|item| item.spec.id.0);
        Ok(availability
            .iter()
            .map(records::CommandInfo::from)
            .collect::<Vec<_>>())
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
    host_value(scope, |canopy, _| Ok(canopy.mode().map(str::to_string)))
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
        ids.push(id.as_u64());
    }
    ret_arg(scope, &ids.to_arg_value())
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
        Ok(ids.into_iter().map(BindingId::as_u64).collect::<Vec<_>>())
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

/// Read session policy without triggering discovery.
fn host_frame_session<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_value(scope, |canopy, _| {
        Ok(commands::serde_to_arg_value(canopy.frame_session())?)
    })
}

/// Request one physical cell for the next paint.
fn host_trace_frame_cell<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let x = decode_arg::<u32>(scope, &mut args, "x")?;
    let y = decode_arg::<u32>(scope, &mut args, "y")?;
    host_value(scope, |canopy, _| canopy.trace_frame_cell(Point::new(x, y)))
}

/// Inspect a trace without entering the paint pipeline.
fn host_frame_cell<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let request = decode_arg::<u64>(scope, &mut HostArgCursor::new(scope, args), "request")?;
    host_value(scope, |canopy, _| {
        super::frames::cell(canopy.frame_cell(request))
    })
}

/// `canopy.snapshot`: copy the last publication into detached Luau records.
fn host_snapshot<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_value(scope, |canopy, _| {
        canopy
            .snapshot()
            .as_deref()
            .map(records::FrameSnapshot::try_from)
            .transpose()
    })
}

/// `canopy.capture`: return the published frame as styled text.
fn host_capture<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_value(scope, |canopy, _| {
        Ok(commands::serde_to_arg_value(screen_capture(canopy)?)?)
    })
}

/// `canopy.shot`: record a capture of the screen in the output of the
/// evaluation.
fn host_shot<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let mut args = HostArgCursor::new(scope, args);
    let id = args.required::<String>("id")?;
    let options = decode_arg::<Option<records::ShotOptions>>(scope, &mut args, "options")?;
    host_unit(scope, |canopy, _| {
        // A refused shot prepares no frame.
        canopy.script.host.ensure_shot_room()?;
        let capture = screen_capture(canopy)?;
        let shot = options.unwrap_or_default().shot(id, capture);
        canopy.script.host.push_shot(shot)
    })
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
    let within = HostArgCursor::new(scope, args).optional::<ScreenArea>("within")?;
    host_value(scope, |canopy, _| {
        screen_text(canopy, within).map(ArgValue::String)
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
    ret_arg(scope, &found.map(records::Rect::from).to_arg_value())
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
    host_value(scope, |canopy, _| Ok(records::notices(canopy)))
}

/// `canopy.desktop_log`: return the copies and URLs that no desktop took.
fn host_desktop_log<'s>(
    scope: &Scope<'s>,
    _args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    host_value(scope, |canopy, _| {
        Ok(records::DesktopLog::from(canopy.desktop_log()))
    })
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
    let mut args = HostArgCursor::new(scope, args);
    let message = args.required::<String>("message")?;
    let options = decode_arg::<Option<records::NotifyOptions>>(scope, &mut args, "options")?;
    let post = options
        .unwrap_or_default()
        .post(message)
        .map_err(|error| arg_error("options", error))?;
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
    host_value(scope, |canopy, _| Ok(canopy.route_trace().to_vec()))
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
        let snapshot = canopy.available_bindings(requested)?;
        Ok(records::BindingSnapshot::from(&snapshot))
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
        let bindings = canopy.menu_bindings(requested, &menu)?;
        Ok(bindings
            .iter()
            .map(records::AvailableBinding::from)
            .collect::<Vec<_>>())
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
        let explanation = canopy.explain_key(requested, key)?;
        Ok(records::KeyRouteExplanation::from(&explanation))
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
    host_value(scope, |canopy, _| {
        let journal = canopy.script_journal();
        Ok(journal
            .iter()
            .map(records::ScriptJournalEntry::from)
            .collect::<Vec<_>>())
    })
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

/// `canopy.on_start`: register a callback to run once, between the layout and
/// the painting of the next frame.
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
    host_value(scope, |canopy, _| Ok(canopy.fixture_infos()))
}

/// `canopy.apply_fixture`: apply a fixture to the running app.
fn host_apply_fixture<'s>(
    scope: &Scope<'s>,
    args: MultiValue<'s>,
) -> StdResult<MultiValue<'s>, RuntimeError> {
    let name = HostArgCursor::new(scope, args).required::<String>("name")?;
    host_unit(scope, |canopy, _| canopy.apply_fixture(&name))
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
    for (class, host_type) in [
        (Class::new("NodeId"), node_handle_type()),
        (
            Class::new("CommandCall").doc(
                "A command and its arguments, which a constructor of the `command` table builds. \
                 The type of a constructed call also names what the command returns, as `result`. \
                 That field exists only for the type checker, and holds no value at run time.",
            ),
            display_type::<ScriptCommandCall>("CommandCall"),
        ),
        (
            Class::new("MenuAction"),
            display_type::<ScriptMenu>("MenuAction"),
        ),
    ] {
        names.reserve(&class.name);
        builder.host_type(class, Arc::new(host_type));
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
             and returns a CommandCall, which `canopy.run` runs now and a binding runs later.",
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
                    let args =
                        commands::CommandArgs::Positional(values_to_args(scope, args.into_vec())?);
                    ret_arg(scope, &dispatch_call(scope, &spec.call_with(args))?)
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
                .doc("Bind the default keys of this owner."),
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
