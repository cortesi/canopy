use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use ruau::{declaration, module, vm::NativeModule};

use crate::{
    commands::{
        CommandParamKind, CommandReturnSpec, CommandSet, CommandSpec, DeclRegistry, TypeNames,
    },
    core::inputmap::IntentCatalog,
    error::Result,
    input::RouteTraceKind,
    runtime::{NoticeLevel, NoticeSource},
    script::FixtureInfo,
};

/// Header comment shared by every rendered canopy API surface.
const PREAMBLE: &str = include_str!("../../../luau/preamble.d.luau");

/// Render the Luau definition file from the modules the surface installs.
///
/// Modules render in the order `prepare_finalize` installs them, so the text
/// and the audited surface never drift.
pub(super) fn render_definitions(
    modules: &[Arc<dyn NativeModule>],
    fixtures: &[FixtureInfo],
) -> String {
    let mut output = String::from(PREAMBLE);
    if !output.ends_with('\n') {
        output.push('\n');
    }
    for module in modules {
        output.push('\n');
        output.push_str(module.declaration().render().trim_end());
        output.push('\n');
    }
    if !fixtures.is_empty() {
        output.push_str("\n-- ===== Fixtures =====\n");
        for fixture in fixtures {
            output.push_str(&format!("-- {}: {}\n", fixture.name, fixture.description));
        }
    }
    output
}

/// Group node-dispatched command specs by owner, including default-binding
/// owners.
pub(super) fn owner_command_specs(
    commands: &CommandSet,
    default_binding_owners: &BTreeSet<String>,
) -> BTreeMap<String, Vec<&'static CommandSpec>> {
    let mut owners: BTreeMap<String, Vec<&'static CommandSpec>> = BTreeMap::new();
    for (_, spec) in commands.iter() {
        owners.entry(spec.owner.to_string()).or_default().push(spec);
    }
    for owner in default_binding_owners {
        owners.entry(owner.clone()).or_default();
    }
    for specs in owners.values_mut() {
        specs.sort_by_key(|spec| spec.id.0);
    }
    owners
}

/// Build a Luau function signature for a command.
pub(super) fn command_fn_sig(spec: &CommandSpec) -> declaration::FunctionSignature {
    let params = command_params_sig(spec);
    match spec.ret {
        CommandReturnSpec::Unit => params,
        CommandReturnSpec::Value(ty) => params.ret(ty.luau_ty()),
    }
}

/// Build the Luau signature of a command constructor: the user parameters of
/// the command, returning a `CommandCall`.
pub(super) fn command_call_sig(spec: &CommandSpec) -> declaration::FunctionSignature {
    command_params_sig(spec).ret(declaration::Type::named("CommandCall"))
}

/// Build a signature that takes the user parameters of a command.
fn command_params_sig(spec: &CommandSpec) -> declaration::FunctionSignature {
    spec.params
        .iter()
        .filter(|param| param.kind == CommandParamKind::User)
        .map(|param| declaration::Parameter::new(param.name, param.ty.luau_ty()))
        .fold(
            declaration::FunctionSignature::new(),
            declaration::FunctionSignature::param,
        )
}

/// Register framework-owned record and alias declarations.
pub(super) fn register_framework_declarations(
    registry: &mut DeclRegistry<'_>,
    intents: &IntentCatalog,
) {
    registry.framework_alias(declaration::Alias::new(
        "Point",
        declaration::Type::table([
            declaration::Field::new("x", declaration::Type::Number),
            declaration::Field::new("y", declaration::Type::Number),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "Size",
        declaration::Type::table([
            declaration::Field::new("w", declaration::Type::Number).doc("Width in cells."),
            declaration::Field::new("h", declaration::Type::Number).doc("Height in cells."),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "Rect",
        declaration::Type::table([
            declaration::Field::new("x", declaration::Type::Number)
                .doc("Left edge in cells from the origin."),
            declaration::Field::new("y", declaration::Type::Number)
                .doc("Top edge in cells from the origin."),
            declaration::Field::new("w", declaration::Type::Number).doc("Width in cells."),
            declaration::Field::new("h", declaration::Type::Number).doc("Height in cells."),
        ]),
    ));
    registry.framework_alias(
        declaration::Alias::new(
            "ScreenTarget",
            declaration::Type::union(["Point", "Rect", "NodeId"].map(declaration::Type::named)),
        )
        .doc(
            "Where a mouse input goes: a point is one cell, and a rectangle or the content \
             rectangle of a node is the middle cell of the part that shows. It is an error when \
             no part shows. The place is read once, after pending changes are prepared.",
        ),
    );
    registry.framework_alias(declaration::Alias::new(
        "NodeIdentity",
        declaration::Type::table([
            declaration::Field::new("scope", declaration::Type::named("NodeId")),
            declaration::Field::new("key", declaration::Type::String),
        ]),
    ));
    registry.framework_alias(
        declaration::Alias::new("NodeInfo", declaration::Type::table(node_info_fields()))
            .doc("Summary information for a node in the widget tree."),
    );
    registry.framework_alias(declaration::Alias::new(
        "CommandTarget",
        declaration::Type::table([
            declaration::Field::new(
                "kind",
                declaration::Type::literals(["exact", "from", "focus"]),
            ),
            declaration::Field::new("node", declaration::Type::named("NodeId").optional())
                .doc("Required for exact and from; omitted for focus."),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "CommandTargetInfo",
        declaration::Type::table([
            declaration::Field::new(
                "kind",
                declaration::Type::literals(["route", "exact", "from", "focus"]),
            ),
            declaration::Field::new("node", declaration::Type::named("NodeId").optional()),
        ]),
    ));
    let action_type = register_action_type(registry, intents);
    registry.framework_alias(
        declaration::Alias::new(
            "Binding",
            declaration::Type::table(
                entry_fields(&action_type)
                    .into_iter()
                    .chain(shared_binding_fields())
                    .collect::<Vec<_>>(),
            ),
        )
        .doc("The bindings of one action. It needs `key`, `mouse`, or both."),
    );
    let mut entry = entry_fields(&action_type);
    entry.push(
        declaration::Field::new("show_in_help", declaration::Type::Boolean.optional())
            .doc("Override the keymap's shortcut-help visibility for this entry."),
    );
    registry.framework_alias(
        declaration::Alias::new("KeymapEntry", declaration::Type::table(entry))
            .doc("One keymap entry. An entry needs `key`, `mouse`, or both."),
    );
    registry.framework_alias(
        declaration::Alias::new(
            "Keymap",
            declaration::Type::table_with_indexer(
                shared_binding_fields(),
                declaration::TableIndexer::new(
                    declaration::Type::Number,
                    declaration::Type::named("KeymapEntry"),
                ),
            ),
        )
        .doc("Shared fields in the named part, and one KeymapEntry per array item."),
    );
    registry.framework_alias(
        declaration::Alias::new(
            "BindingSelector",
            declaration::Type::table(selector_fields()),
        )
        .doc(
            "Application bindings to change. Without `mode` and `tier`, it matches the bindings \
             outside every mode.",
        ),
    );
    let mut rebind_fields = selector_fields();
    rebind_fields.push(
        declaration::Field::new("group", declaration::Type::String.optional()).doc(
            "Framework group to match in place of the application bindings, such as `picker`. \
             `canopy.bindings()` reports the group of each framework binding. It excludes `mode` \
             and `tier`.",
        ),
    );
    registry.framework_alias(
        declaration::Alias::new("RebindSelector", declaration::Type::table(rebind_fields)).doc(
            "Bindings to move. Without `group`, it matches application bindings as a \
             `BindingSelector` does.",
        ),
    );
    registry.framework_alias(declaration::Alias::new(
        "CursorShape",
        declaration::Type::literals(["block", "underline"]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "CursorMotion",
        declaration::Type::literals(["steady", "blink", "pulse"]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "CursorLook",
        declaration::Type::table([
            declaration::Field::new("shape", declaration::Type::named("CursorShape").optional()),
            declaration::Field::new("color", declaration::Type::String.optional())
                .doc("Cursor color as #rrggbb."),
            declaration::Field::new(
                "motion",
                declaration::Type::named("CursorMotion").optional(),
            ),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "CursorInfo",
        declaration::Type::table([
            declaration::Field::new("node", declaration::Type::named("NodeId"))
                .doc("Node that declared the cursor."),
            declaration::Field::new("x", declaration::Type::Number),
            declaration::Field::new("y", declaration::Type::Number),
            declaration::Field::new("role", declaration::Type::String)
                .doc("Cursor role, such as cursor/vi/insert."),
            declaration::Field::new("shape", declaration::Type::named("CursorShape")),
            declaration::Field::new("color", declaration::Type::String)
                .doc("Painted cursor color as #rrggbb."),
            declaration::Field::new("motion", declaration::Type::named("CursorMotion")),
            declaration::Field::new("primary", declaration::Type::Boolean)
                .doc("True for the cursor of the deepest focused node that declared one."),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "MotionOptions",
        declaration::Type::table([
            declaration::Field::new("enabled", declaration::Type::Boolean.optional())
                .doc("Whether cells move. False keeps every cell at rest."),
            declaration::Field::new("max_fps", declaration::Type::Number.optional())
                .doc("Most samples a second of continuous motion."),
            declaration::Field::new("idle_ms", declaration::Type::Number.optional())
                .doc("Milliseconds without input after which repeating motion rests."),
            declaration::Field::new("blink_ms", declaration::Type::Number.optional())
                .doc("Milliseconds without input after which the cursor stops blinking."),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "MouseSpec",
        declaration::Type::String,
    ));
    registry.framework_alias(declaration::Alias::new(
        "FixtureInfo",
        declaration::Type::table([
            declaration::Field::new("name", declaration::Type::String)
                .doc("Stable fixture name used by automation tooling."),
            declaration::Field::new("description", declaration::Type::String)
                .doc("Human-readable description of the state the fixture creates."),
        ]),
    ));
    register_binding_info(registry);
    register_command_info(registry);
    register_observation_info(registry);
}

/// Return the fields that select application bindings.
fn selector_fields() -> Vec<declaration::Field> {
    vec![
        declaration::Field::new("mode", declaration::Type::String.optional())
            .doc("Named mode to match. It excludes `tier`."),
        declaration::Field::new("path", declaration::Type::String.optional())
            .doc("Exact text of the path filter to match, as `canopy.bindings()` reports it."),
        declaration::Field::new(
            "tier",
            declaration::Type::literals(["global", "default"]).optional(),
        )
        .doc("Tier to match."),
    ]
}

/// Return a field type that takes one `item` or an array of them.
fn one_or_many(item: &declaration::Type) -> declaration::Type {
    declaration::Type::union([item.clone(), item.clone().array()])
}

/// Return the fields of a keymap entry that a `Binding` has too.
fn entry_fields(action_type: &declaration::Type) -> Vec<declaration::Field> {
    vec![
        declaration::Field::new("key", one_or_many(&declaration::Type::String).optional())
            .doc("One key spec, or an array of key specs. Each spec makes a binding."),
        declaration::Field::new(
            "mouse",
            one_or_many(&declaration::Type::named("MouseSpec")).optional(),
        )
        .doc("One mouse spec, or an array of mouse specs. Each spec makes a binding."),
        declaration::Field::new("description", declaration::Type::String.optional()).doc(
            "User-facing description of the bindings. The default is the first sentence of the \
             command's documentation, or the registered text of the intent. A function, a menu, \
             and a command without documentation need one.",
        ),
        declaration::Field::new("action", action_type.clone()).doc(
            "A CommandCall, a MenuAction from `canopy.menu`, a function, or a registered intent \
             name. An intent takes keys only and runs before_widget.",
        ),
    ]
}

/// Return the fields that the bindings of a `Keymap` share, which a `Binding`
/// has too.
fn shared_binding_fields() -> Vec<declaration::Field> {
    vec![
        declaration::Field::new("mode", declaration::Type::String.optional())
            .doc("Mode of the bindings. Nil or empty uses the default mode."),
        declaration::Field::new("path", one_or_many(&declaration::Type::String).optional()).doc(
            "One path filter, such as `editor/*`, or an array of path filters. Each filter makes \
             its own bindings. A global binding without one matches every path.",
        ),
        declaration::Field::new(
            "phase",
            declaration::Type::literals(["before_widget", "after_widget"]).optional(),
        )
        .doc(
            "Dispatch phase relative to the widget. The default is after_widget. An intent always \
             runs before_widget.",
        ),
        declaration::Field::new("tier", declaration::Type::literals(["global"]).optional())
            .doc("Use the global tier. A global binding cannot name a mode."),
        declaration::Field::new("show_in_help", declaration::Type::Boolean.optional())
            .doc("Show the bindings in shortcut help. Defaults to true; routing is unaffected."),
    ]
}

/// Register `IntentName` for the catalog's intents, and return the binding
/// action union.
fn register_action_type(
    registry: &mut DeclRegistry<'_>,
    intents: &IntentCatalog,
) -> declaration::Type {
    let mut doc = String::from(
        "Registered intent name. The route offers the intent to the focused \
         widget; a widget that accepts it consumes the key.",
    );
    for (name, description) in intents.iter() {
        doc.push_str(&format!("\n`{name}`: {description}"));
    }
    let literals = intents.iter().map(|(name, _)| name).collect::<Vec<_>>();
    registry.framework_alias(
        declaration::Alias::new("IntentName", declaration::Type::literals(literals)).doc(doc),
    );
    declaration::Type::union([
        declaration::Type::named("CommandCall"),
        declaration::Type::named("MenuAction"),
        declaration::Type::func(declaration::FunctionSignature::new()),
        declaration::Type::named("IntentName"),
    ])
}

/// The binding tier field shared by binding records.
fn tier_field() -> declaration::Field {
    declaration::Field::new(
        "tier",
        declaration::Type::literals(["framework", "global", "mode", "default"]),
    )
    .doc("Resolution tier, in resolution order: framework, global, mode, then default.")
}

/// The binding phase field shared by binding records.
fn phase_field() -> declaration::Field {
    declaration::Field::new(
        "phase",
        declaration::Type::literals(["before_widget", "after_widget"]),
    )
    .doc("Phase relative to widget input handling. An intent is before_widget.")
}

/// The labels of `BindingActionKind`, as binding records carry them.
const ACTION_KINDS: [&str; 4] = ["script", "command", "intent", "menu"];

/// The binding action-kind field shared by binding records.
fn action_field() -> declaration::Field {
    declaration::Field::new("action", declaration::Type::literals(ACTION_KINDS))
        .doc("Kind of action the binding runs. `menu` opens a menu.")
}

/// Register the active-binding discovery record.
fn register_binding_info(registry: &mut DeclRegistry<'_>) {
    registry.framework_alias(declaration::Alias::new(
        "BindingInfo",
        declaration::Type::table([
            declaration::Field::new("id", declaration::Type::Number)
                .doc("Stable numeric binding identifier."),
            declaration::Field::new("input", declaration::Type::String)
                .doc("Normalized key or mouse spec string."),
            declaration::Field::new("input_type", declaration::Type::literals(["key", "mouse"])),
            tier_field(),
            declaration::Field::new("group", declaration::Type::String.optional())
                .doc("Framework group, when the tier is framework."),
            declaration::Field::new("mode", declaration::Type::String.optional())
                .doc("Named mode, when the tier is mode."),
            declaration::Field::new("path", declaration::Type::String)
                .doc("Path filter string used when matching the focused path."),
            phase_field(),
            declaration::Field::new("command", declaration::Type::String.optional()),
            declaration::Field::new("arguments", declaration::Type::Any.optional()),
            declaration::Field::new(
                "command_target",
                declaration::Type::named("CommandTargetInfo").optional(),
            ),
            declaration::Field::new("description", declaration::Type::String)
                .doc("Required user-facing description."),
            declaration::Field::new("show_in_help", declaration::Type::Boolean)
                .doc("Whether shortcut help displays this binding. Routing is unaffected."),
            declaration::Field::new("source", declaration::Type::String.optional())
                .doc("Diagnostic source for application bindings."),
            action_field(),
            declaration::Field::new("intent", declaration::Type::String.optional())
                .doc("Intent name, present when the action is an intent."),
            declaration::Field::new("menu", declaration::Type::String.optional())
                .doc("Mode the binding opens, present when the action is a menu."),
        ]),
    ));
}

/// Register command discovery records.
fn register_command_info(registry: &mut DeclRegistry<'_>) {
    registry.framework_alias(declaration::Alias::new(
        "CommandParamInfo",
        declaration::Type::table([
            declaration::Field::new("name", declaration::Type::String)
                .doc("Parameter name used for named invocation."),
            declaration::Field::new("kind", declaration::Type::literals(["injected", "user"]))
                .doc("Whether the parameter is injected or user-supplied."),
            declaration::Field::new(
                "requirement",
                declaration::Type::literals(["event", "mouse"]).optional(),
            )
            .doc("Injected context kind. Optional parameters do not require its presence."),
            declaration::Field::new("rust_type", declaration::Type::String)
                .doc("Rust type name from command metadata."),
            declaration::Field::new("luau_type", declaration::Type::String)
                .doc("Luau type rendered for this parameter."),
            declaration::Field::new("doc", declaration::Type::String.optional()),
            declaration::Field::new("optional", declaration::Type::Boolean)
                .doc("True when the caller may omit the parameter."),
        ]),
    ));
    let mut fields = vec![
        declaration::Field::new("name", declaration::Type::String)
            .doc("Command name relative to its owner table."),
        declaration::Field::new("owner", declaration::Type::String).doc("Widget owner name."),
        declaration::Field::new("doc", declaration::Type::String.optional()),
        declaration::Field::new(
            "params",
            declaration::Type::named("CommandParamInfo").array(),
        )
        .doc("Parameter metadata in declaration order."),
        declaration::Field::new("ret", declaration::Type::String)
            .doc("Luau return type rendered for this command."),
        declaration::Field::new("ret_doc", declaration::Type::String.optional()),
    ];
    fields.extend(command_availability_fields());
    registry.framework_alias(declaration::Alias::new(
        "CommandInfo",
        declaration::Type::table(fields),
    ));
}

/// Register observation and diagnostics records.
fn register_observation_info(registry: &mut DeclRegistry<'_>) {
    register_snapshot_info(registry);
    registry.framework_alias(declaration::Alias::new(
        "ScreenCell",
        declaration::Type::table([
            declaration::Field::new("x", declaration::Type::Number),
            declaration::Field::new("y", declaration::Type::Number),
            declaration::Field::new("text", declaration::Type::String)
                .doc("Rendered grapheme text for this cell."),
            declaration::Field::new("fg", declaration::Type::String)
                .doc("Resolved foreground color as #rrggbb."),
            declaration::Field::new("bg", declaration::Type::String)
                .doc("Resolved background color as #rrggbb."),
            declaration::Field::new("attrs", declaration::Type::String.array())
                .doc("Resolved text attributes such as bold or underline."),
            declaration::Field::new("continuation", declaration::Type::Boolean)
                .doc("True when this cell continues a wide grapheme."),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "CaptureStyle",
        declaration::Type::table([
            declaration::Field::new("fg", declaration::Type::String)
                .doc("Foreground color as #rrggbb."),
            declaration::Field::new("bg", declaration::Type::String)
                .doc("Background color as #rrggbb."),
            declaration::Field::new("attrs", declaration::Type::String.array().optional())
                .doc("Text attributes such as bold or underline, absent when none is on."),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "CaptureRun",
        declaration::Type::table([
            declaration::Field::new("text", declaration::Type::String).doc("Text in one style."),
            declaration::Field::new("style", declaration::Type::Number)
                .doc("Index of the style in the styles of the capture, from 0."),
            declaration::Field::new("cells", declaration::Type::Number)
                .doc("Cells that the run covers. A wide grapheme covers two."),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "ScreenCapture",
        declaration::Type::table([
            declaration::Field::new("width", declaration::Type::Number).doc("Width in cells."),
            declaration::Field::new("height", declaration::Type::Number).doc("Height in cells."),
            declaration::Field::new("styles", declaration::Type::named("CaptureStyle").array())
                .doc("The distinct styles of the frame."),
            declaration::Field::new(
                "rows",
                declaration::Type::named("CaptureRun").array().array(),
            )
            .doc("The runs of each row, top to bottom. The runs of a row fill its width."),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "RouteTraceEntry",
        declaration::Type::table([
            declaration::Field::new(
                "kind",
                declaration::Type::literals(RouteTraceKind::ALL.map(RouteTraceKind::label)),
            )
            .doc("What this entry records."),
            declaration::Field::new("node", declaration::Type::named("NodeId").optional()),
            declaration::Field::new("path", declaration::Type::String)
                .doc("Focused path visible to this step."),
            declaration::Field::new("detail", declaration::Type::String),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "NoticeLevel",
        declaration::Type::literals(NoticeLevel::ALL.map(NoticeLevel::label)),
    ));
    registry.framework_alias(declaration::Alias::new(
        "Notice",
        declaration::Type::table([
            declaration::Field::new("id", declaration::Type::Number)
                .doc("Identity of this log entry."),
            declaration::Field::new("message", declaration::Type::String)
                .doc("Human-readable message."),
            declaration::Field::new("level", declaration::Type::named("NoticeLevel"))
                .doc("How the notice reads; a worse level shows longer as a toast."),
            declaration::Field::new("repeats", declaration::Type::Number)
                .doc("How many posts this entry holds: 1 for a notice posted once."),
            declaration::Field::new("live", declaration::Type::Boolean)
                .doc("Whether the notice shows now, as a toast in its time."),
            declaration::Field::new("kind", declaration::Type::String.optional()).doc(
                "Stable failure category of a caught failure, as script error payloads report it.",
            ),
            declaration::Field::new(
                "source",
                declaration::Type::literals(NoticeSource::ALL.map(NoticeSource::label)).optional(),
            )
            .doc("Where a caught failure arose: a binding, a widget handler, or a poll."),
            declaration::Field::new("node", declaration::Type::named("NodeId").optional())
                .doc("Node the binding, handler, or poll of a caught failure ran on, when known."),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "NotifyOptions",
        declaration::Type::table([
            declaration::Field::new("level", declaration::Type::named("NoticeLevel").optional())
                .doc("How the notice reads and shows. Defaults to info."),
            declaration::Field::new("duration", declaration::Type::Number.optional()).doc(
                "Seconds a toast shows. Without one, the level sets it: two for info, four \
                     for a warning, and six for an error.",
            ),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "DesktopLog",
        declaration::Type::table([
            declaration::Field::new("copied", declaration::Type::String.array())
                .doc("Each copied text, oldest first. An image is the string `image WxH`."),
            declaration::Field::new("opened", declaration::Type::String.array())
                .doc("Each opened URL, oldest first."),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "AvailableBinding",
        declaration::Type::table([
            declaration::Field::new("id", declaration::Type::Number)
                .doc("Stable numeric binding identifier."),
            declaration::Field::new("input", declaration::Type::String)
                .doc("Normalized key spec, or mouse spec in mouse_bindings."),
            declaration::Field::new(
                "command",
                declaration::Type::table({
                    let mut fields = vec![
                        declaration::Field::new("command", declaration::Type::String),
                        declaration::Field::new("arguments", declaration::Type::Any),
                        declaration::Field::new(
                            "command_target",
                            declaration::Type::named("CommandTargetInfo"),
                        ),
                    ];
                    fields.extend(command_availability_fields());
                    fields
                })
                .optional(),
            ),
            declaration::Field::new("description", declaration::Type::String),
            declaration::Field::new("show_in_help", declaration::Type::Boolean)
                .doc("Whether shortcut help displays this binding. Discovery still includes it."),
            tier_field(),
            declaration::Field::new("group", declaration::Type::String.optional())
                .doc("Framework group, when the tier is framework."),
            declaration::Field::new("mode", declaration::Type::String.optional())
                .doc("Named mode, when the tier is mode."),
            declaration::Field::new("path", declaration::Type::String),
            declaration::Field::new("route_path", declaration::Type::String)
                .doc("Route path at which this binding wins."),
            action_field(),
            declaration::Field::new("intent", declaration::Type::String.optional())
                .doc("Intent name, present when the action is an intent."),
            declaration::Field::new("menu", declaration::Type::String.optional())
                .doc("Menu name, present when the action opens a menu."),
            phase_field(),
            declaration::Field::new("source", declaration::Type::String.optional())
                .doc("Diagnostic source when available."),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "BindingSnapshot",
        declaration::Type::table([
            declaration::Field::new("focus", declaration::Type::named("NodeId")),
            declaration::Field::new("focus_path", declaration::Type::String)
                .doc("Path from root to focus."),
            declaration::Field::new("active_modes", declaration::Type::String.array())
                .doc("Active modes in resolution order."),
            declaration::Field::new("menu", declaration::Type::String.optional())
                .doc("Open menu, which takes the next key. It is absent while a framework modal suspends it."),
            declaration::Field::new("framework_group", declaration::Type::String.optional())
                .doc("Framework group the open modal admits."),
            declaration::Field::new(
                "bindings",
                declaration::Type::named("AvailableBinding").array(),
            )
            .doc("Effective key bindings, each with a route to the node where it acts."),
            declaration::Field::new(
                "mouse_bindings",
                declaration::Type::named("AvailableBinding").array(),
            )
            .doc(
                "Effective mouse bindings for the context, routed from the requested node \
                 rather than from the pointer.",
            ),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "KeyExpectation",
        declaration::Type::table([
            declaration::Field::new(
                "kind",
                declaration::Type::literals([
                    "widget",
                    "binding",
                    "menu",
                    "menu_dismiss",
                    "unhandled",
                ]),
            ),
            declaration::Field::new("node", declaration::Type::named("NodeId").optional())
                .doc("Required when kind is widget."),
            declaration::Field::new("binding", declaration::Type::Number.optional())
                .doc("Required when kind is binding or menu."),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "StepBinding",
        declaration::Type::table([
            declaration::Field::new("id", declaration::Type::Number)
                .doc("Stable numeric binding identifier."),
            action_field(),
            phase_field(),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "KeyRouteStep",
        declaration::Type::table([
            declaration::Field::new("node", declaration::Type::named("NodeId")),
            declaration::Field::new("path", declaration::Type::String),
            declaration::Field::new(
                "binding",
                declaration::Type::named("StepBinding").optional(),
            )
            .doc("Binding selected at this node, when one exists."),
            declaration::Field::new("accepts", declaration::Type::Boolean)
                .doc("Whether the node's widget accepts the key."),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "KeyRouteOutcome",
        declaration::Type::table([
            declaration::Field::new(
                "kind",
                declaration::Type::literals([
                    "binding",
                    "menu",
                    "widget",
                    "menu_dismiss",
                    "unhandled",
                ]),
            ),
            declaration::Field::new("binding", declaration::Type::Number.optional())
                .doc("Winning binding, when kind is binding or menu."),
            declaration::Field::new("node", declaration::Type::named("NodeId").optional())
                .doc("Node where the binding acts, or the consuming widget."),
            declaration::Field::new("path", declaration::Type::String.optional())
                .doc("Route path of node."),
            declaration::Field::new(
                "action",
                declaration::Type::literals(ACTION_KINDS).optional(),
            )
            .doc("Kind of action the winning binding runs. `menu` opens a menu."),
            declaration::Field::new(
                "phase",
                declaration::Type::literals(["before_widget", "after_widget"]).optional(),
            )
            .doc("Phase of the winning binding."),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "KeyRouteExplanation",
        declaration::Type::table([
            declaration::Field::new("key", declaration::Type::String),
            declaration::Field::new("focus", declaration::Type::named("NodeId")),
            declaration::Field::new("focus_path", declaration::Type::String),
            declaration::Field::new("steps", declaration::Type::named("KeyRouteStep").array()),
            declaration::Field::new("outcome", declaration::Type::named("KeyRouteOutcome")),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "ScriptAssertionInfo",
        declaration::Type::table([
            declaration::Field::new("passed", declaration::Type::Boolean),
            declaration::Field::new("message", declaration::Type::String),
        ]),
    ));
    registry.framework_alias(declaration::Alias::new(
        "ScriptJournalEntry",
        declaration::Type::table([
            declaration::Field::new("id", declaration::Type::Number).doc("Monotonic journal id."),
            declaration::Field::new("origin", declaration::Type::String)
                .doc("Script origin such as eval, config, or startup."),
            declaration::Field::new("source", declaration::Type::String),
            declaration::Field::new("ok", declaration::Type::Boolean)
                .doc("True when evaluation completed successfully."),
            declaration::Field::new("error", declaration::Type::String.optional())
                .doc("Error message when evaluation failed."),
            declaration::Field::new("logs", declaration::Type::String.array()),
            declaration::Field::new(
                "assertions",
                declaration::Type::named("ScriptAssertionInfo").array(),
            ),
            declaration::Field::new("duration_ms", declaration::Type::Number)
                .doc("Wall-clock duration in milliseconds."),
        ]),
    ));
}

/// Declare detached frame records with explicit display and clipping semantics.
fn register_snapshot_info(registry: &mut DeclRegistry<'_>) {
    use declaration::{Alias, Field, Type};
    registry.framework_alias(Alias::new(
        "SemanticActionStatus",
        Type::table([
            Field::new("kind", Type::literals(["enabled", "disabled"])),
            Field::new("reason", Type::String.optional()),
        ]),
    ));
    registry.framework_alias(Alias::new(
        "WidgetSemantics",
        Type::table([
            Field::new("role", Type::String.optional()),
            Field::new("label", Type::String.optional()),
            Field::new("value", Type::String.optional()),
            Field::new("selected", Type::Boolean.optional()),
            Field::new("selected_keys", Type::Any.array()),
            Field::new("checked_keys", Type::Any.array()),
            Field::new(
                "activation_status",
                Type::named("SemanticActionStatus").optional(),
            ),
        ]),
    ));
    registry.framework_alias(Alias::new(
        "NodeSnapshot",
        Type::table([
            Field::new("id", Type::named("NodeId")),
            Field::new("parent", Type::named("NodeId").optional()),
            Field::new("children", Type::named("NodeId").array()),
            Field::new("name", Type::String),
            Field::new("identity", Type::named("NodeIdentity").optional()),
            Field::new("attached", Type::Boolean),
            Field::new("displayed", Type::Boolean),
            Field::new("intersects_viewport", Type::Boolean),
            Field::new("rect", Type::named("Rect").optional()),
            Field::new("content_rect", Type::named("Rect").optional()),
            Field::new("scroll", Type::named("Point").optional()),
            Field::new("canvas", Type::named("Size").optional()),
            Field::new("focused", Type::Boolean),
            Field::new("semantics", Type::named("WidgetSemantics")),
        ]),
    ));
    registry.framework_alias(Alias::new(
        "FrameSnapshot",
        Type::table([
            Field::new("frame_id", Type::Number),
            Field::new("size", Type::named("Size")).doc("Screen size in cells."),
            Field::new("focus", Type::named("NodeId").optional()),
            Field::new("nodes", Type::named("NodeSnapshot").array()),
            Field::new("cells", Type::named("ScreenCell").array().array()),
            Field::new("cursors", Type::named("CursorInfo").array())
                .doc("Cursors the frame painted, the primary cursor first."),
        ]),
    ));
}

/// Add command-owned declaration dependencies to a generated owner module.
pub(super) fn register_owner_dependencies(
    builder: &mut module::Builder,
    names: &mut TypeNames,
    specs: &[&'static CommandSpec],
) {
    register_dependencies(DeclRegistry::native_module(builder, names), specs);
}

/// Reference the declaration dependencies of commands that another module
/// declares.
pub(super) fn register_extern_dependencies(
    builder: &mut module::Builder,
    names: &mut TypeNames,
    specs: &[&'static CommandSpec],
) {
    register_dependencies(DeclRegistry::extern_module(builder, names), specs);
}

/// Claim the name of every type that a command takes or returns, and fail when
/// two types have one name.
///
/// The definitions of one command agree on the names of its types, but each
/// widget type can mean another Rust type by a name, so this reads them all.
pub(super) fn claim_type_names(names: &mut TypeNames, commands: &CommandSet) -> Result<()> {
    let mut discarded = module::Builder::new("types");
    let mut specs: Vec<_> = commands.iter().map(|(_, spec)| spec).collect();
    specs.extend(commands.definitions());
    register_extern_dependencies(&mut discarded, names, &specs);
    names.check()
}

/// Walk the parameter and return types of commands into a registry.
fn register_dependencies(mut registry: DeclRegistry<'_>, specs: &[&'static CommandSpec]) {
    for spec in specs {
        for param in spec
            .params
            .iter()
            .filter(|param| param.kind == CommandParamKind::User)
        {
            param.ty.luau_decls(&mut registry);
        }
        if let CommandReturnSpec::Value(ty) = spec.ret {
            ty.luau_decls(&mut registry);
        }
    }
}

/// Compose command docs and parameter tags for a command table field.
pub(super) fn command_doc(spec: &CommandSpec) -> Option<String> {
    let mut lines = Vec::new();
    if let Some(long) = spec.doc {
        for line in long.lines().filter(|line| !line.trim().is_empty()) {
            lines.push(line.trim().to_string());
        }
    }
    for param in spec
        .params
        .iter()
        .filter(|param| param.kind == CommandParamKind::User)
    {
        if let Some(doc) = param.ty.doc {
            lines.push(format!("@param {} {doc}", param.name));
        }
    }
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Node record fields.
fn node_info_fields() -> Vec<declaration::Field> {
    vec![
        declaration::Field::new("id", declaration::Type::named("NodeId"))
            .doc("Stable node handle for use in other API calls."),
        declaration::Field::new("name", declaration::Type::String)
            .doc("Node name, which is its segment in paths."),
        declaration::Field::new(
            "identity",
            declaration::Type::named("NodeIdentity").optional(),
        )
        .doc("Application key and explicit arena scope, if registered."),
        declaration::Field::new("focused", declaration::Type::Boolean)
            .doc("True when this node currently owns focus."),
        declaration::Field::new("on_focus_path", declaration::Type::Boolean)
            .doc("True when this node lies on the path to the focused node."),
        declaration::Field::new("hidden", declaration::Type::Boolean)
            .doc("True when the node's hidden flag is set."),
        declaration::Field::new("parent", declaration::Type::named("NodeId").optional())
            .doc("Parent node, or nil at the root and for detached nodes."),
        declaration::Field::new("children", declaration::Type::named("NodeId").array())
            .doc("Direct child nodes in tree order."),
        declaration::Field::new("rect", declaration::Type::named("Rect").optional())
            .doc("Outer rectangle on screen, or nil for zero-sized nodes."),
        declaration::Field::new("content_rect", declaration::Type::named("Rect").optional())
            .doc("Inner content rectangle after padding, or nil when zero-sized."),
        declaration::Field::new("canvas", declaration::Type::named("Size"))
            .doc("Total scrollable canvas size in content coordinates."),
        declaration::Field::new("scroll", declaration::Type::named("Point"))
            .doc("Current viewport origin within the canvas."),
        declaration::Field::new("accept_focus", declaration::Type::Boolean)
            .doc("True when the widget reports that it can accept focus."),
    ]
}

/// Shared command availability fields for command and binding records.
fn command_availability_fields() -> Vec<declaration::Field> {
    vec![
        declaration::Field::new("available", declaration::Type::Boolean)
            .doc("True when the command can resolve from the current script origin."),
        declaration::Field::new("target", declaration::Type::named("NodeId").optional())
            .doc("Current target node, when a node command can resolve."),
        declaration::Field::new(
            "status",
            declaration::Type::literals(["enabled", "disabled"]).optional(),
        ),
        declaration::Field::new("disabled_reason", declaration::Type::String.optional()),
        declaration::Field::new(
            "missing_requirements",
            declaration::Type::literals(["event", "mouse"]).array(),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::ACTION_KINDS;
    use crate::input::BindingActionKind;

    #[test]
    fn the_declared_action_kinds_are_the_binding_labels() {
        let labels = [
            BindingActionKind::Script,
            BindingActionKind::Command,
            BindingActionKind::Intent,
            BindingActionKind::Menu,
        ]
        .map(BindingActionKind::label);
        assert_eq!(labels, ACTION_KINDS);
    }
}
