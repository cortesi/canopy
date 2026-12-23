use proc_macro2::TokenStream;
use quote::quote;
use syn::{Attribute, Data, DeriveInput, Error, Field, Fields, LitStr, Result, ext::IdentExt};

use crate::parse;

/// Expand `#[derive(ScriptRecord)]` for one input.
pub fn expand(input: &DeriveInput) -> Result<TokenStream> {
    let ident = &input.ident;
    let fields = record_fields(input)?;
    let record = LitStr::new(&ident.unraw().to_string(), ident.span());
    let record_doc = doc_tokens(&input.attrs);

    let mut names = Vec::new();
    let mut encoded = Vec::new();
    let mut decoded = Vec::new();
    let mut declared = Vec::new();
    let mut dependencies = Vec::new();
    for field in fields {
        let Some(ident) = &field.ident else {
            return Err(Error::new_spanned(field, NAMED_FIELDS));
        };
        let name = LitStr::new(&ident.unraw().to_string(), ident.span());
        let ty = &field.ty;
        let doc = doc_tokens(&field.attrs);
        let (read, optional) = if takes_default(field)? {
            (quote! { or_default }, quote! { .optional() })
        } else {
            (quote! { required }, quote! {})
        };
        encoded.push(quote! {
            (#name.to_string(), <#ty as ::canopy::commands::ToArgValue>::to_arg_value(self.#ident))
        });
        decoded.push(quote! { #ident: fields.#read::<#ty>(#name)? });
        declared.push(quote! {
            ::canopy::commands::declaration::Field::new(
                #name,
                <#ty as ::canopy::commands::CommandType>::luau_ty() #optional,
            )
            #doc
        });
        dependencies.push(quote! {
            <#ty as ::canopy::commands::CommandType>::luau_decls(registry);
        });
        names.push(name);
    }

    Ok(quote! {
        impl ::canopy::commands::ToArgValue for #ident {
            fn to_arg_value(self) -> ::canopy::commands::ArgValue {
                ::canopy::commands::ArgValue::Map(::std::collections::BTreeMap::from([
                    #(#encoded),*
                ]))
            }
        }

        impl ::canopy::commands::FromArgValue for #ident {
            fn from_arg_value(
                value: &::canopy::commands::ArgValue,
            ) -> ::std::result::Result<Self, ::canopy::commands::CommandError> {
                let fields =
                    ::canopy::commands::RecordFields::new(#record, &[#(#names),*], value)?;
                Ok(Self { #(#decoded),* })
            }
        }

        impl ::canopy::commands::CommandType for #ident {
            fn luau_ty() -> ::canopy::commands::declaration::Type {
                ::canopy::commands::declaration::Type::named(#record)
            }

            fn luau_decls(registry: &mut ::canopy::commands::DeclRegistry<'_>) {
                if !registry.begin(#record, ::std::any::type_name::<Self>()) {
                    return;
                }
                #(#dependencies)*
                registry.alias(
                    ::canopy::commands::declaration::Alias::new(
                        #record,
                        ::canopy::commands::declaration::Type::table([#(#declared),*]),
                    )
                    #record_doc,
                );
            }
        }
    })
}

/// Why a struct with other fields is refused.
const NAMED_FIELDS: &str = "a script record needs named fields, which name the fields of its table";

/// Return the fields of a struct that can be a record, or say why it cannot.
fn record_fields(input: &DeriveInput) -> Result<impl Iterator<Item = &Field>> {
    let ident = &input.ident;
    let Data::Struct(data) = &input.data else {
        return Err(Error::new_spanned(
            ident,
            "`ScriptRecord` can only be derived for a struct",
        ));
    };
    if !input.generics.params.is_empty() {
        return Err(Error::new_spanned(
            &input.generics,
            "a script record takes no type parameter, lifetime, or constant, because its name \
             stands for one Luau type",
        ));
    }
    if let Some(attr) = script_attrs(&input.attrs).next() {
        return Err(Error::new_spanned(
            attr,
            "a `script` attribute goes on a field of the record",
        ));
    }
    match &data.fields {
        Fields::Named(fields) if fields.named.is_empty() => Err(Error::new_spanned(
            ident,
            "a script record needs at least one field",
        )),
        Fields::Named(fields) => Ok(fields.named.iter()),
        Fields::Unnamed(_) | Fields::Unit => Err(Error::new_spanned(ident, NAMED_FIELDS)),
    }
}

/// Return whether a field has `#[script(default)]`, the one attribute that it
/// takes.
fn takes_default(field: &Field) -> Result<bool> {
    let mut default = false;
    for attr in script_attrs(&field.attrs) {
        attr.parse_nested_meta(|meta| {
            if !meta.path.is_ident("default") {
                return Err(meta.error("a field takes only `#[script(default)]`"));
            }
            if default {
                return Err(meta.error("`default` is given twice"));
            }
            default = true;
            Ok(())
        })?;
    }
    Ok(default)
}

/// Return the `#[script(..)]` attributes among `attrs`.
pub fn script_attrs(attrs: &[Attribute]) -> impl Iterator<Item = &Attribute> {
    attrs.iter().filter(|attr| attr.path().is_ident("script"))
}

/// Render the documentation of a declared item as a call that attaches it.
fn doc_tokens(attrs: &[Attribute]) -> TokenStream {
    parse::doc_string(attrs).map_or_else(TokenStream::new, |doc| quote! { .doc(#doc) })
}
