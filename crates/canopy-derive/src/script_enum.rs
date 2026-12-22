use convert_case::{Case, Casing};
use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Error, LitStr, Result, ext::IdentExt};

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
    let type_name = LitStr::new(&ident.unraw().to_string(), ident.span());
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
