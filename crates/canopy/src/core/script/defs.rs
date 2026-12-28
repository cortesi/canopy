use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use ruau::{declaration, module, vm::NativeModule};

use super::records;
use crate::{
    commands::{
        CommandParamKind, CommandReturnSpec, CommandSet, CommandSpec, CommandType, DeclRegistry,
        TypeNames,
    },
    core::inputmap::IntentCatalog,
    error::Result,
    input::{BindingPhase, RouteTraceEntry},
    script::FixtureInfo,
    style::themes::Theme,
    tree::NodeIdentity,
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
            for line in format!("{}: {}", fixture.name, fixture.description).lines() {
                output.push_str(&format!("-- {line}\n"));
            }
        }
    }
    output
}

/// Group the node commands that scripts call by owner, including the owners of
/// default bindings. An owner whose commands are all hidden is not there
/// without such bindings.
pub(super) fn owner_command_specs(
    commands: &CommandSet,
    default_binding_owners: &BTreeSet<String>,
) -> BTreeMap<String, Vec<&'static CommandSpec>> {
    let mut owners: BTreeMap<String, Vec<&'static CommandSpec>> = BTreeMap::new();
    for (_, spec) in commands.iter().filter(|(_, spec)| !spec.hidden) {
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
/// the command, returning a `CommandCall` that names the result of the command.
pub(super) fn command_call_sig(spec: &CommandSpec) -> declaration::FunctionSignature {
    command_params_sig(spec).ret(call_type(match spec.ret {
        CommandReturnSpec::Unit => declaration::Type::Nil,
        CommandReturnSpec::Value(ty) => ty.luau_ty(),
    }))
}

/// Return the type of a `CommandCall` whose command returns `result`.
///
/// The type checker reads the result of `canopy.run` from the field `result`,
/// which no call holds at run time.
pub(super) fn call_type(result: declaration::Type) -> declaration::Type {
    declaration::Type::Intersection(vec![
        declaration::Type::named("CommandCall"),
        declaration::Type::table([declaration::Field::new("result", result).read_only()]),
    ])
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
        "MouseSpec",
        declaration::Type::String,
    ));
    register_capture(registry);
    register_records(registry);
    super::frames::declarations(registry);
}

/// Declare each record that a function of the `canopy` table takes or returns,
/// with the records and enums that its fields name.
fn register_records(registry: &mut DeclRegistry<'_>) {
    records::Point::luau_decls(registry);
    records::Size::luau_decls(registry);
    records::Rect::luau_decls(registry);
    NodeIdentity::luau_decls(registry);
    FixtureInfo::luau_decls(registry);
    records::NodeInfo::luau_decls(registry);
    RouteTraceEntry::luau_decls(registry);
    records::BindingInfo::luau_decls(registry);
    records::BindingSnapshot::luau_decls(registry);
    records::CommandInfo::luau_decls(registry);
    records::CursorLook::luau_decls(registry);
    records::DesktopLog::luau_decls(registry);
    records::FrameSnapshot::luau_decls(registry);
    records::KeyExpectation::luau_decls(registry);
    records::KeyRouteExplanation::luau_decls(registry);
    records::MotionOptions::luau_decls(registry);
    records::Notice::luau_decls(registry);
    records::NotifyOptions::luau_decls(registry);
    records::ScriptJournalEntry::luau_decls(registry);
    records::ShotOptions::luau_decls(registry);
    Theme::luau_decls(registry);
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
        declaration::Field::new("phase", BindingPhase::luau_ty().optional()).doc(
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

/// Declare the serde form of the decorations shared by captures and snapshots.
fn register_borders(registry: &mut DeclRegistry<'_>) {
    use declaration::{Alias, Field, Type};

    let color = |default| {
        Type::union([
            Type::literals([default]),
            Type::table([Field::new("Rgb", Type::Number.array())]),
            Type::table([Field::new("Palette", Type::Number)]),
        ])
    };
    registry.framework_alias(
        Alias::new(
            "CapturedJunction",
            Type::table([
                Field::new("arms", Type::Number)
                    .doc("Left, right, top and bottom in bits 8 through 11."),
                Field::new("width", Type::Number).doc("Thickness in 1/256 of the cell width."),
                Field::new("stem_width", Type::Number.optional())
                    .doc("Independent divider thickness on a decorated T."),
                Field::new("color", color("Foreground")),
                Field::new(
                    "style",
                    Type::literals(["Solid", "Double", "Dashed", "Dotted"]),
                ),
                Field::new("radius", Type::Number)
                    .doc("Radius in 1/256 of the cell width, zero for square corners."),
                Field::new("x", Type::Number)
                    .doc("Position from the left in 1/256 of horizontal travel."),
                Field::new("y", Type::Number)
                    .doc("Position from the top in 1/256 of vertical travel."),
                Field::new("gap", color("Default").optional())
                    .doc("Color of one stroke width of clearance over background text."),
                Field::new(
                    "span",
                    Type::table([
                        Field::new("start", Type::Number),
                        Field::new("end", Type::Number),
                        Field::new("width", Type::Number),
                        Field::new("position", Type::Number),
                        Field::new("color", color("Foreground")),
                        Field::new(
                            "style",
                            Type::literals(["Solid", "Double", "Dashed", "Dotted"]),
                        ),
                    ])
                    .optional(),
                ),
                Field::new("left", color("Foreground").optional()),
                Field::new("right", color("Foreground").optional()),
                Field::new("top", color("Foreground").optional()),
                Field::new("bottom", color("Foreground").optional()),
                Field::new("nw", color("Default").optional()),
                Field::new("ne", color("Default").optional()),
                Field::new("se", color("Default").optional()),
                Field::new("sw", color("Default").optional()),
            ]),
        )
        .doc("Absent arm colors inherit the stroke. An absent fill leaves the region untouched."),
    );
    registry.framework_alias(Alias::new(
        "BorderRun",
        Type::table([
            Field::new("x", Type::Number).doc("First screen column, from zero."),
            Field::new("y", Type::Number).doc("First screen row, from zero."),
            Field::new("vertical", Type::Boolean)
                .doc("True for a run down the column, false for a run to the right."),
            Field::new("len", Type::Number).doc("Length in physical cells."),
            Field::new("junction", Type::named("CapturedJunction"))
                .doc("Rule above text and images, repeated in every cell of the run."),
        ]),
    ));
}

/// Declare the styled text of a frame that `canopy.capture` returns.
fn register_capture(registry: &mut DeclRegistry<'_>) {
    register_borders(registry);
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
            declaration::Field::new(
                "borders",
                declaration::Type::named("BorderRun").array().optional(),
            )
            .doc("Resolved border runs, absent when the screen has none."),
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

/// Claim the name of every type that a command of scripts takes or returns, and
/// fail when two types have one name. A hidden command declares no type.
///
/// The definitions of one command agree on the names of its types, but each
/// widget type can mean another Rust type by a name, so this reads them all.
pub(super) fn claim_type_names(names: &mut TypeNames, commands: &CommandSet) -> Result<()> {
    let mut discarded = module::Builder::new("types");
    let mut specs: Vec<_> = commands.iter().map(|(_, spec)| spec).collect();
    specs.extend(commands.definitions());
    specs.retain(|spec| !spec.hidden);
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
