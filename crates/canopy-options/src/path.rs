//! The paths that the `options` commands take, each checked against the
//! declared options.
//!
//! Luau knows the paths of an application as unions of strings, so the type
//! check of a script finds a wrong path. A path that reaches a command in
//! another way fails to decode.

use std::{any::type_name, marker::PhantomData};

use canopy::commands::{
    ArgValue, CommandError, CommandType, DeclRegistry, FromArgValue, ToArgValue, declaration,
};

use crate::model::{OptionGroup, Schema};

/// The Luau name of the union of every option path.
const LEAF_TYPE: &str = "OptionPath";

/// The Luau name of the union of every group path.
const GROUP_TYPE: &str = "OptionGroupPath";

/// Declare a path type, which a call decodes from a string that `known` finds
/// in the schema of the options. `noun` names the path in the error of another
/// string.
macro_rules! path_type {
    ($(#[$doc:meta])* $name:ident, $noun:literal, $known:expr) => {
        $(#[$doc])*
        pub struct $name<T> {
            /// The path.
            path: String,
            /// The root group of the options.
            root: PhantomData<fn() -> T>,
        }

        impl<T> $name<T> {
            /// Return the path as text.
            pub(crate) fn as_str(&self) -> &str {
                &self.path
            }
        }

        impl<T> ToArgValue for $name<T> {
            fn to_arg_value(self) -> ArgValue {
                ArgValue::String(self.path)
            }
        }

        impl<T: OptionGroup> FromArgValue for $name<T> {
            fn from_arg_value(value: &ArgValue) -> Result<Self, CommandError> {
                let path = String::from_arg_value(value)?;
                let known: fn(&Schema, &str) -> bool = $known;
                if !known(&Schema::of::<T>(), &path) {
                    return Err(CommandError::conversion(format!(
                        concat!("unknown ", $noun, " `{}`"),
                        path
                    )));
                }
                Ok(Self {
                    path,
                    root: PhantomData,
                })
            }
        }
    };
}

path_type!(
    /// The dotted path of one option of the root group `T`, such as
    /// `listing.hidden`.
    ///
    /// Luau declares it as `OptionPath`, the union of the paths of `T`. Only
    /// decoding makes one, so it always names an option.
    LeafPath,
    "option",
    |schema, path| schema.leaf(path).is_some()
);

path_type!(
    /// The dotted path of one group of the root group `T`, such as `listing`.
    ///
    /// Luau declares it as `OptionGroupPath`, the union of the paths of the
    /// groups below `T`, or `never` when it has none. The root has no path.
    /// Only decoding makes one, so it always names a group.
    GroupPath,
    "option group",
    is_group
);

path_type!(
    /// The dotted path of one option or one group of the root group `T`.
    ///
    /// Luau declares it as `OptionPath | OptionGroupPath`. Only decoding makes
    /// one, so it always names one of them.
    AnyPath,
    "option or group",
    |schema, path| schema.leaf(path).is_some() || is_group(schema, path)
);

/// Return whether `path` is one of the group paths of `schema`.
fn is_group(schema: &Schema, path: &str) -> bool {
    schema.groups().iter().any(|group| group == path)
}

/// Declare the alias `name` of the Rust type `rust` as the union of `paths`.
fn declare(
    registry: &mut DeclRegistry<'_>,
    name: &'static str,
    rust: &'static str,
    doc: &'static str,
    paths: impl FnOnce() -> Vec<String>,
) {
    if !registry.begin(name, rust) {
        return;
    }
    let paths = paths();
    let union = if paths.is_empty() {
        declaration::Type::named("never")
    } else {
        declaration::Type::literals(paths)
    };
    registry.alias(declaration::Alias::new(name, union).doc(doc));
}

impl<T: OptionGroup> CommandType for LeafPath<T> {
    fn luau_ty() -> declaration::Type {
        declaration::Type::named(LEAF_TYPE)
    }

    fn luau_decls(registry: &mut DeclRegistry<'_>) {
        let doc = "The dotted path of an option.";
        declare(registry, LEAF_TYPE, type_name::<Self>(), doc, || {
            let schema = Schema::of::<T>();
            schema
                .leaves()
                .iter()
                .map(|(path, _)| path.clone())
                .collect()
        });
    }
}

impl<T: OptionGroup> CommandType for GroupPath<T> {
    fn luau_ty() -> declaration::Type {
        declaration::Type::named(GROUP_TYPE)
    }

    fn luau_decls(registry: &mut DeclRegistry<'_>) {
        let doc = "The dotted path of a group of options.";
        declare(registry, GROUP_TYPE, type_name::<Self>(), doc, || {
            Schema::of::<T>().groups()
        });
    }
}

impl<T: OptionGroup> CommandType for AnyPath<T> {
    fn luau_ty() -> declaration::Type {
        declaration::Type::union([LeafPath::<T>::luau_ty(), GroupPath::<T>::luau_ty()])
    }

    fn luau_decls(registry: &mut DeclRegistry<'_>) {
        LeafPath::<T>::luau_decls(registry);
        GroupPath::<T>::luau_decls(registry);
    }
}
