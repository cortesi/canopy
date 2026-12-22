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

use convert_case::{Case, Casing};
use quote::quote;
use syn::{ItemImpl, Result, parse_macro_input};

/// Generate command metadata and wrappers for `#[command]` methods in an impl
/// block.
///
/// Each command gets a `spec_*` accessor for its `CommandSpec` and a `call_*`
/// builder with typed user parameters. Both have the method's visibility.
/// Builders omit context and injected parameters. A context parameter is
/// `&dyn canopy::Context`, `&mut dyn canopy::Context`, or, for a read,
/// `&dyn canopy::ViewContext`.
/// `#[command(enabled = "method")]` adds a read-only eligibility hook. The
/// method takes `&self` and `&dyn canopy::ViewContext`, then either nothing or
/// every user parameter of the command in order, and returns
/// `canopy::error::Result<canopy::commands::CommandStatus>`. A hook that takes
/// the parameters judges each call by its arguments; arguments that do not
/// decode disable the call.
/// `#[command(ignore_result)]` declares that a non-unit return value is
/// intentionally discarded instead of published in command metadata.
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

/// Derive command conversions for a fieldless enum.
///
/// This emits `CommandType`, `ToArgValue`, and `FromArgValue`
/// implementations. Each variant crosses the command boundary as its
/// snake_case name, which is also a string literal in the generated Luau
/// type. Parsing accepts that name in any ASCII case.
#[proc_macro_derive(CommandEnum)]
pub fn derive_command_enum(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = parse_macro_input!(input as syn::DeriveInput);
    match expand_command_enum(input) {
        Ok(tokens) => tokens.into(),
        Err(error) => error.to_compile_error().into(),
    }
}

/// Expand the `CommandEnum` derive for one input.
fn expand_command_enum(input: syn::DeriveInput) -> Result<proc_macro2::TokenStream> {
    let ident = input.ident;
    let type_name = syn::LitStr::new(&ident.to_string(), ident.span());
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();

    let syn::Data::Enum(data) = input.data else {
        return Err(syn::Error::new_spanned(
            &ident,
            "CommandEnum can only be derived for enums",
        ));
    };

    let mut variants = Vec::new();
    for variant in data.variants {
        if !variant.fields.is_empty() {
            return Err(syn::Error::new_spanned(
                &variant.ident,
                "CommandEnum only supports fieldless variants",
            ));
        }
        variants.push(variant.ident);
    }

    let names = variants
        .iter()
        .map(|variant| variant.to_string().to_case(Case::Snake))
        .collect::<Vec<_>>();

    let to_match_arms = variants
        .iter()
        .zip(&names)
        .map(|(variant, name)| quote! { Self::#variant => #name });

    let from_match_arms = variants.iter().zip(&names).map(|(variant, name)| {
        quote! { if value.eq_ignore_ascii_case(#name) { return Ok(Self::#variant); } }
    });

    let luau_values = names.iter();

    Ok(quote! {
        impl #impl_generics ::canopy::commands::ToArgValue for #ident #ty_generics #where_clause {
            fn to_arg_value(self) -> ::canopy::commands::ArgValue {
                let name = match self {
                    #(#to_match_arms,)*
                };
                ::canopy::commands::ArgValue::String(name.to_string())
            }
        }

        impl #impl_generics ::canopy::commands::FromArgValue for #ident #ty_generics #where_clause {
            fn from_arg_value(
                v: &::canopy::commands::ArgValue,
            ) -> ::std::result::Result<Self, ::canopy::commands::CommandError> {
                let ::canopy::commands::ArgValue::String(value) = v else {
                    return Err(::canopy::commands::CommandError::type_mismatch("String", v));
                };
                #(#from_match_arms)*
                Err(::canopy::commands::CommandError::conversion(format!(
                    "unknown enum variant: {value}"
                )))
            }
        }

        impl #impl_generics ::canopy::commands::CommandType for #ident #ty_generics #where_clause {
            fn luau_ty() -> ::canopy::commands::declaration::Type {
                ::canopy::commands::declaration::Type::named(#type_name)
            }

            fn luau_decls(registry: &mut ::canopy::commands::DeclRegistry<'_>) {
                if !registry.begin(#type_name, ::std::any::type_name::<Self>()) {
                    return;
                }
                registry.alias(::canopy::commands::declaration::Alias::new(
                    #type_name,
                    ::canopy::commands::declaration::Type::literals([#(#luau_values),*]),
                ));
            }
        }
    })
}
