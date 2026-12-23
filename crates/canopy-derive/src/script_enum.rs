use convert_case::{Case, Casing};
use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Error, Ident, LitStr, Result, ext::IdentExt};

use crate::record::script_attrs;

/// Expand `#[derive(ScriptEnum)]` for one input.
pub fn expand(input: &DeriveInput) -> Result<TokenStream> {
    let ident = &input.ident;
    let Data::Enum(data) = &input.data else {
        return Err(Error::new_spanned(
            ident,
            "`ScriptEnum` can only be derived for an enum",
        ));
    };
    if !input.generics.params.is_empty() {
        return Err(Error::new_spanned(
            &input.generics,
            "a script enum takes no type parameter, lifetime, or constant, because its name \
             stands for one Luau type",
        ));
    }
    if data.variants.is_empty() {
        return Err(Error::new_spanned(
            ident,
            "a script enum needs at least one variant",
        ));
    }

    let mut names = Vec::new();
    let mut labels = Vec::new();
    for variant in &data.variants {
        if let Some(attr) = script_attrs(&variant.attrs).next() {
            return Err(Error::new_spanned(
                attr,
                "a `script` attribute goes on the enum, not on a variant",
            ));
        }
        if !variant.fields.is_empty() {
            return Err(Error::new_spanned(
                &variant.ident,
                "a variant of a script enum has no fields, because a script writes only its name",
            ));
        }
        let words = variant.ident.unraw().to_string();
        let name = words.to_case(Case::Snake);
        if names.contains(&name) {
            return Err(Error::new_spanned(
                &variant.ident,
                format!("two variants are both named `{name}`"),
            ));
        }
        names.push(name);
        labels.push(words.to_case(Case::Lower));
    }
    // A literal of its own span, because the API captures print the source text
    // of the span.
    let type_name = type_name(input)?.unraw().to_string();
    let variants = data.variants.iter().map(|variant| &variant.ident);

    Ok(quote! {
        impl ::canopy::commands::ScriptEnum for #ident {
            const TYPE_NAME: &'static str = #type_name;
            const ALL: &'static [Self] = &[#(Self::#variants),*];
            const VARIANTS: &'static [::canopy::commands::Variant] = &[
                #(::canopy::commands::Variant { name: #names, label: #labels, key: None }),*
            ];
        }
    })
}

/// Return the name of the Luau type: the one in `#[script(name = "...")]`, or
/// else that of the enum.
fn type_name(input: &DeriveInput) -> Result<Ident> {
    let mut name = None;
    for attr in script_attrs(&input.attrs) {
        attr.parse_nested_meta(|meta| {
            if !meta.path.is_ident("name") {
                return Err(meta.error("a script enum takes only `#[script(name = \"..\")]`"));
            }
            if name.is_some() {
                return Err(meta.error("`name` is given twice"));
            }
            name = Some(meta.value()?.parse::<LitStr>()?.parse()?);
            Ok(())
        })?;
    }
    Ok(name.unwrap_or_else(|| input.ident.clone()))
}
