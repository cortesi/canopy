#![deny(unsafe_code)]
//! Proc-macro support for canopy commands and nodes.

/// Command metadata token emission.
mod codegen;
/// Parsed command metadata model.
mod model;
/// Parsing support for `derive_commands`.
mod parse;
/// Expansion of the record derive.
mod record;
/// Expansion of the enum derive.
mod script_enum;

use syn::{ItemImpl, parse_macro_input};

/// Generate command metadata and wrappers for `#[command]` methods in an impl
/// block.
///
/// Each command gets a `spec_*` accessor for its `CommandSpec`, a `call_*`
/// builder with typed user parameters, and a `callback_*` builder. All have the
/// method's visibility. Builders omit context and injected parameters. A
/// context parameter is `&dyn canopy::Context`, `&mut dyn canopy::Context`, or,
/// for a read, `&dyn canopy::ViewContext`.
///
/// The `callback_*` builder makes a `canopy::commands::Callback`, which a host
/// gives to a widget for one of its events. The event gives the last user
/// parameter, whose type is the type of the callback, or `()` for a command
/// without one. The builder takes the context of the host, as
/// `&dyn canopy::ViewContext`, and then the other user parameters.
///
/// `#[command(enabled = "method")]` adds a read-only eligibility hook. The
/// method takes `&self` and `&dyn canopy::ViewContext`, then either nothing or
/// every user parameter of the command in order, and returns
/// `canopy::error::Result<canopy::commands::CommandStatus>`. A hook that takes
/// the parameters judges each call by its arguments; arguments that do not
/// decode disable the call.
/// `#[command(ignore_result)]` declares that a non-unit return value is
/// intentionally discarded instead of published in command metadata.
///
/// `#[command(label = "Show key bindings")]` names the command for a person.
/// The command palette offers a command that no key runs only with a label, so
/// give one to each command that a person should find there. A command without
/// a label is for scripts and keys. `#[command(group = "Help")]` sets the
/// heading that a list of commands puts the command under, which is otherwise
/// the owner in words. Neither can be empty.
///
/// `#[command(hidden)]` marks a command that only Rust calls, through its
/// `call_*` or `callback_*` builder: the handler of an event, the answer to a
/// question, or the command of a framework key. Scripts and lists of commands
/// do not have it.
///
/// Method documentation may use `@param name text` lines to document user
/// parameters and `@return text` to document the returned value. A tag goes
/// on in the lines after it, up to a blank line or another tag, so a wrapped
/// tag keeps its text. These tagged lines are removed from the command's main
/// documentation.
#[proc_macro_attribute]
pub fn derive_commands(
    attr: proc_macro::TokenStream,
    input: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    if !attr.is_empty() {
        return syn::Error::new_spanned(
            proc_macro2::TokenStream::from(attr),
            "#[derive_commands] takes no arguments",
        )
        .to_compile_error()
        .into();
    }
    let input = parse_macro_input!(input as ItemImpl);
    match codegen::expand_derive_commands(&input) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

/// Mark a method as a command inside an impl using `#[derive_commands]`.
///
/// The outer macro consumes this attribute. Using `#[command]` on its own is
/// an error because no command metadata or dispatch wrapper would be emitted.
#[proc_macro_attribute]
pub fn command(
    _attr: proc_macro::TokenStream,
    input: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    let input = proc_macro2::TokenStream::from(input);
    syn::Error::new_spanned(
        input,
        "#[command] requires #[derive_commands] on the containing impl",
    )
    .to_compile_error()
    .into()
}

/// Make a struct a record that scripts read and write.
///
/// The derive implements `ToArgValue`, `FromArgValue`, and `CommandType` of
/// `canopy::commands`, which each field needs too. The Luau type has the name
/// and the documentation of the struct and of its fields. Two types of one name
/// fail the build of an application whose commands use both.
///
/// - An `Option` field may be absent or nil, and so may an `ArgValue` field.
/// - `#[script(default)]` lets a field be absent or nil, and then takes
///   `Default::default()`. Luau shows it as optional.
/// - Any other field is required. A field that the struct does not have is an
///   error.
///
/// The struct needs named fields, and takes no generic parameter.
#[proc_macro_derive(ScriptRecord, attributes(script))]
pub fn derive_script_record(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = parse_macro_input!(input as syn::DeriveInput);
    match record::expand(&input) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

/// Make a fieldless enum one that scripts name.
///
/// The derive implements `canopy::commands::ScriptEnum`, which gives the enum
/// its command conversions and its Luau type. Each variant crosses to scripts
/// as its snake_case name, and its label is the name in words. The Luau type is
/// the union of the names, under the name of the enum, or under `Name` with
/// `#[script(name = "Name")]` on the enum.
///
/// The enum needs a variant, takes no generic parameter, and is `Copy` and
/// `PartialEq`. For an enum that is an option, derive
/// `canopy_options::OptionEnum` in place of this.
#[proc_macro_derive(ScriptEnum, attributes(script))]
pub fn derive_script_enum(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = parse_macro_input!(input as syn::DeriveInput);
    match script_enum::expand(&input) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}
