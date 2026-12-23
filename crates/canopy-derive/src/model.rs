use syn::Type;

/// Arguments to the "command" derive macro.
#[derive(Debug, Default)]
pub struct MacroArgs {
    /// Ignore command return value when dispatching.
    pub(crate) ignore_result: bool,
    /// Read-only command eligibility method.
    pub(crate) enabled: Option<syn::Ident>,
    /// Name that the author gave the command for a person.
    pub(crate) label: Option<String>,
    /// Heading that a list of commands puts the command under, or `None` for
    /// the owner in words.
    pub(crate) group: Option<String>,
    /// Whether only Rust calls the command.
    pub(crate) hidden: bool,
}

/// Classification of command parameter sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamKind {
    /// Context receiver parameter.
    Context {
        /// Whether the reference is mutable.
        mutable: bool,
    },
    /// Extractor-provided parameter.
    Injected,
    /// User-provided argument parameter.
    User,
}

/// Parsed metadata for a command parameter.
#[derive(Debug, Clone)]
pub struct ParamMeta {
    /// Rust identifier for binding.
    pub(crate) ident: syn::Ident,
    /// User-facing parameter identifier.
    pub(crate) user_ident: syn::Ident,
    /// Normalized parameter name.
    pub(crate) name: String,
    /// Original Rust type.
    pub(crate) ty: Type,
    /// Type rendered to a string.
    pub(crate) ty_str: String,
    /// Parameter classification.
    pub(crate) kind: ParamKind,
    /// Whether the parameter is optional.
    pub(crate) is_option: bool,
    /// Optional parameter documentation from `@param` tags.
    pub(crate) doc: Option<String>,
}

/// Classification of command return types.
#[derive(Debug, Clone)]
pub enum ReturnKind {
    /// Unit return.
    Unit,
    /// Non-unit return.
    Value {
        /// Original Rust type.
        ty: Box<Type>,
        /// Rendered return type name.
        ty_str: String,
    },
}

/// Parsed metadata for a command return type.
#[derive(Debug, Clone)]
pub struct ReturnMeta {
    /// Whether the command returns a Result.
    pub(crate) is_result: bool,
    /// Return type classification.
    pub(crate) kind: ReturnKind,
    /// Optional return documentation from an `@return` tag.
    pub(crate) doc: Option<String>,
}

/// Parsed metadata describing a command.
#[derive(Debug, Clone)]
pub struct CommandMeta {
    /// Conditional compilation gates shared by every generated item.
    pub(crate) cfg_attrs: Vec<syn::Attribute>,
    /// Command name (snake_case), without the `r#` of a raw identifier.
    pub(crate) name: String,
    /// Identifier that calls the method, which can be raw.
    pub(crate) method: syn::Ident,
    /// Visibility of the command method, which the generated accessor and
    /// builders share.
    pub(crate) vis: syn::Visibility,
    /// Owner type name.
    pub(crate) owner: String,
    /// Name that the author gave the command for a person.
    pub(crate) label: Option<String>,
    /// Heading that a list of commands puts the command under.
    pub(crate) group: String,
    /// Whether only Rust calls the command.
    pub(crate) hidden: bool,
    /// Parameters in declaration order.
    pub(crate) params: Vec<ParamMeta>,
    /// Whether the return value is ignored.
    pub(crate) ignore_result: bool,
    /// Read-only command eligibility method.
    pub(crate) enabled: Option<syn::Ident>,
    /// Whether the eligibility method takes the command's user parameters.
    pub(crate) enabled_params: bool,
    /// Return type metadata.
    pub(crate) ret: ReturnMeta,
    /// Command documentation, taken from the method's doc comment.
    pub(crate) doc: Option<String>,
}

/// The source used to bind a user-supplied command argument.
#[derive(Debug, Clone, Copy)]
pub enum UserBindingSource {
    /// Bind from a positional argument list.
    Positional(usize),
    /// Bind from a normalized named argument map.
    Named,
}
