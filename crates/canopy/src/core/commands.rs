use std::{
    any::{Any, TypeId, type_name},
    collections::{BTreeMap, HashMap, HashSet},
    error::Error as StdError,
    fmt,
    sync::Arc,
};

pub use ruau::declaration;
use ruau::module;
use serde::Serialize;
use serde_json::{Number as JsonNumber, Value as JsonValue};

use crate::{
    Context, NodeId, ViewContext,
    core::{
        Core,
        context::CoreViewContext,
        node::Node,
        world::{CoreOwner, WidgetOperation},
    },
    error::{Error, Result as CoreResult, ScriptErrorKind},
    input::{Event, mouse::MouseEvent},
};

/// Canonical dynamic representation for command arguments and return values.
#[derive(Clone, Debug, PartialEq)]
pub enum ArgValue {
    /// Null value.
    Null,
    /// Boolean value.
    Bool(bool),
    /// Integer value.
    Int(i64),
    /// Unsigned integer value.
    UInt(u64),
    /// Float value.
    Float(f64),
    /// String value.
    String(String),
    /// Opaque node handle.
    Node(NodeId),
    /// Array value.
    Array(Vec<Self>),
    /// Map value.
    Map(BTreeMap<String, Self>),
}

impl ArgValue {
    /// Human-readable variant name for diagnostics.
    fn kind_name(&self) -> &'static str {
        match self {
            Self::Null => "Null",
            Self::Bool(_) => "Bool",
            Self::Int(_) => "Int",
            Self::UInt(_) => "UInt",
            Self::Float(_) => "Float",
            Self::String(_) => "String",
            Self::Node(_) => "NodeId",
            Self::Array(_) => "Array",
            Self::Map(_) => "Map",
        }
    }

    /// Convert this dynamic value into external automation JSON.
    ///
    /// Opaque `NodeId` values become descriptive tokens for reporting.
    pub fn to_external_json_value(&self) -> Result<JsonValue, CommandError> {
        Ok(match self {
            Self::Null => JsonValue::Null,
            Self::Bool(value) => JsonValue::Bool(*value),
            Self::Int(value) => JsonValue::Number(JsonNumber::from(*value)),
            Self::UInt(value) => JsonValue::Number(JsonNumber::from(*value)),
            Self::Float(value) => JsonNumber::from_f64(*value)
                .map(JsonValue::Number)
                .ok_or_else(|| CommandError::conversion("float value is not finite"))?,
            Self::String(value) => JsonValue::String(value.clone()),
            Self::Node(id) => JsonValue::Object(
                node_token_fields(*id)
                    .into_iter()
                    .map(|(key, value)| (key.to_string(), JsonValue::String(value)))
                    .collect(),
            ),
            Self::Array(values) => JsonValue::Array(
                values
                    .iter()
                    .map(Self::to_external_json_value)
                    .collect::<Result<_, _>>()?,
            ),
            Self::Map(values) => JsonValue::Object(
                values
                    .iter()
                    .map(|(key, value)| Ok((key.clone(), value.to_external_json_value()?)))
                    .collect::<Result<_, CommandError>>()?,
            ),
        })
    }
}

/// Convert a typed value into an ArgValue.
///
/// Derive [`ScriptRecord`](crate::ScriptRecord) for a struct, and
/// [`ScriptEnum`](macro@crate::ScriptEnum) for an enum with no fields.
pub trait ToArgValue {
    /// Encode the value as an ArgValue.
    fn to_arg_value(self) -> ArgValue;
}

/// Convert an ArgValue into a typed value.
///
/// Derive [`ScriptRecord`](crate::ScriptRecord) for a struct, and
/// [`ScriptEnum`](macro@crate::ScriptEnum) for an enum with no fields.
pub trait FromArgValue: Sized {
    /// Decode the value from an ArgValue. An error of a value within another
    /// names its place, which [`CommandError::at`] adds.
    fn from_arg_value(v: &ArgValue) -> Result<Self, CommandError>;
}

impl ToArgValue for ArgValue {
    fn to_arg_value(self) -> ArgValue {
        self
    }
}

impl ToArgValue for bool {
    fn to_arg_value(self) -> ArgValue {
        ArgValue::Bool(self)
    }
}

impl ToArgValue for String {
    fn to_arg_value(self) -> ArgValue {
        ArgValue::String(self)
    }
}

impl ToArgValue for &str {
    fn to_arg_value(self) -> ArgValue {
        ArgValue::String(self.to_string())
    }
}

impl ToArgValue for Arc<str> {
    fn to_arg_value(self) -> ArgValue {
        ArgValue::String(self.to_string())
    }
}

impl ToArgValue for f32 {
    fn to_arg_value(self) -> ArgValue {
        ArgValue::Float(f64::from(self))
    }
}

impl ToArgValue for f64 {
    fn to_arg_value(self) -> ArgValue {
        ArgValue::Float(self)
    }
}

/// Implement `ToArgValue` for signed integer primitives.
macro_rules! impl_int_to_arg_value {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl ToArgValue for $ty {
                fn to_arg_value(self) -> ArgValue {
                    ArgValue::Int(i64::from(self))
                }
            }
        )+
    };
}

impl_int_to_arg_value!(i8, i16, i32, i64);

impl ToArgValue for isize {
    fn to_arg_value(self) -> ArgValue {
        ArgValue::Int(self as i64)
    }
}

/// Implement `ToArgValue` for unsigned integer primitives.
macro_rules! impl_uint_to_arg_value {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl ToArgValue for $ty {
                fn to_arg_value(self) -> ArgValue {
                    ArgValue::UInt(u64::from(self))
                }
            }
        )+
    };
}

impl_uint_to_arg_value!(u8, u16, u32, u64);

impl ToArgValue for usize {
    fn to_arg_value(self) -> ArgValue {
        ArgValue::UInt(self as u64)
    }
}

impl ToArgValue for NodeId {
    fn to_arg_value(self) -> ArgValue {
        ArgValue::Node(self)
    }
}

impl<T> ToArgValue for Option<T>
where
    T: ToArgValue,
{
    fn to_arg_value(self) -> ArgValue {
        match self {
            Some(value) => value.to_arg_value(),
            None => ArgValue::Null,
        }
    }
}

impl<T> ToArgValue for Vec<T>
where
    T: ToArgValue,
{
    fn to_arg_value(self) -> ArgValue {
        ArgValue::Array(self.into_iter().map(ToArgValue::to_arg_value).collect())
    }
}

impl FromArgValue for bool {
    fn from_arg_value(v: &ArgValue) -> Result<Self, CommandError> {
        match v {
            ArgValue::Bool(value) => Ok(*value),
            other => Err(CommandError::type_mismatch("bool", other)),
        }
    }
}

impl FromArgValue for String {
    fn from_arg_value(v: &ArgValue) -> Result<Self, CommandError> {
        match v {
            ArgValue::String(value) => Ok(value.clone()),
            other => Err(CommandError::type_mismatch("String", other)),
        }
    }
}

impl FromArgValue for Arc<str> {
    fn from_arg_value(v: &ArgValue) -> Result<Self, CommandError> {
        match v {
            ArgValue::String(value) => Ok(value.as_str().into()),
            other => Err(CommandError::type_mismatch("String", other)),
        }
    }
}

impl FromArgValue for NodeId {
    fn from_arg_value(v: &ArgValue) -> Result<Self, CommandError> {
        match v {
            ArgValue::Node(value) => Ok(*value),
            other => Err(CommandError::type_mismatch("NodeId", other)),
        }
    }
}

/// Build a conversion error for a numeric value outside the target type's
/// range.
fn out_of_range<T>(value: impl fmt::Display) -> CommandError {
    CommandError::conversion(format!(
        "value {value} out of range for {}",
        type_name::<T>()
    ))
}

/// Implement `FromArgValue` for the integer primitives.
macro_rules! impl_int_from_arg_value {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl FromArgValue for $ty {
                fn from_arg_value(v: &ArgValue) -> Result<Self, CommandError> {
                    match v {
                        ArgValue::Int(value) => <$ty>::try_from(*value)
                            .map_err(|_| out_of_range::<$ty>(*value)),
                        ArgValue::UInt(value) => <$ty>::try_from(*value)
                            .map_err(|_| out_of_range::<$ty>(*value)),
                        other => Err(CommandError::type_mismatch(stringify!($ty), other)),
                    }
                }
            }
        )+
    };
}

impl_int_from_arg_value!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

impl FromArgValue for f32 {
    fn from_arg_value(v: &ArgValue) -> Result<Self, CommandError> {
        let value = match v {
            ArgValue::Float(value) => *value,
            ArgValue::Int(value) => *value as f64,
            ArgValue::UInt(value) => *value as f64,
            other => return Err(CommandError::type_mismatch("f32", other)),
        };
        if value.is_finite() && value >= f64::from(Self::MIN) && value <= f64::from(Self::MAX) {
            Ok(value as Self)
        } else {
            Err(out_of_range::<Self>(value))
        }
    }
}

impl FromArgValue for f64 {
    fn from_arg_value(v: &ArgValue) -> Result<Self, CommandError> {
        match v {
            ArgValue::Float(value) => Ok(*value),
            ArgValue::Int(value) => Ok(*value as Self),
            ArgValue::UInt(value) => Ok(*value as Self),
            other => Err(CommandError::type_mismatch("f64", other)),
        }
    }
}

impl<T> FromArgValue for Option<T>
where
    T: FromArgValue,
{
    fn from_arg_value(v: &ArgValue) -> Result<Self, CommandError> {
        match v {
            ArgValue::Null => Ok(None),
            _ => T::from_arg_value(v).map(Some),
        }
    }
}

impl<T> FromArgValue for Vec<T>
where
    T: FromArgValue,
{
    fn from_arg_value(v: &ArgValue) -> Result<Self, CommandError> {
        match v {
            ArgValue::Array(values) => values
                .iter()
                .enumerate()
                .map(|(index, value)| {
                    T::from_arg_value(value).map_err(|error| error.at(&format!("[{}]", index + 1)))
                })
                .collect(),
            // A script writes an empty list as `{}`, which has no shape of its
            // own.
            ArgValue::Map(fields) if fields.is_empty() => Ok(Self::new()),
            other => Err(CommandError::type_mismatch("Vec", other)),
        }
    }
}

impl FromArgValue for ArgValue {
    fn from_arg_value(v: &ArgValue) -> Result<Self, CommandError> {
        Ok(v.clone())
    }
}

/// Static Luau type metadata for values in command signatures.
pub trait CommandType {
    /// Luau type expression for this Rust value.
    fn luau_ty() -> declaration::Type;

    /// Registers declaration items needed by this type.
    fn luau_decls(_registry: &mut DeclRegistry<'_>) {}
}

impl CommandType for ArgValue {
    fn luau_ty() -> declaration::Type {
        declaration::Type::Any
    }
}

impl CommandType for bool {
    fn luau_ty() -> declaration::Type {
        declaration::Type::Boolean
    }
}

impl CommandType for String {
    fn luau_ty() -> declaration::Type {
        declaration::Type::String
    }
}

impl CommandType for &str {
    fn luau_ty() -> declaration::Type {
        declaration::Type::String
    }
}

impl CommandType for Arc<str> {
    fn luau_ty() -> declaration::Type {
        declaration::Type::String
    }
}

impl CommandType for NodeId {
    fn luau_ty() -> declaration::Type {
        declaration::Type::named("NodeId")
    }

    fn luau_decls(registry: &mut DeclRegistry<'_>) {
        registry.extern_ty("NodeId");
    }
}

/// Implement numeric command type metadata for primitive numbers.
macro_rules! impl_number_command_type {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl CommandType for $ty {
                fn luau_ty() -> declaration::Type {
                    declaration::Type::Number
                }
            }
        )+
    };
}

impl_number_command_type!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, f32, f64);

impl<T: CommandType> CommandType for Option<T> {
    fn luau_ty() -> declaration::Type {
        T::luau_ty().optional()
    }

    fn luau_decls(registry: &mut DeclRegistry<'_>) {
        T::luau_decls(registry);
    }
}

impl<T: CommandType> CommandType for Vec<T> {
    fn luau_ty() -> declaration::Type {
        T::luau_ty().array()
    }

    fn luau_decls(registry: &mut DeclRegistry<'_>) {
        T::luau_decls(registry);
    }
}

/// One variant of a [`ScriptEnum`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Variant {
    /// The `snake_case` name that scripts and option files use.
    pub name: &'static str,
    /// The text that a panel shows.
    pub label: &'static str,
    /// The accelerator of the variant in a panel.
    pub key: Option<char>,
}

/// The variants of a fieldless enum that scripts name.
///
/// Derive it with [`ScriptEnum`](macro@crate::ScriptEnum). An enum that is an
/// option takes the `OptionEnum` derive of `canopy-options`, which implements
/// it too. The trait gives the enum its command conversions and its Luau type.
pub trait ScriptEnum: Copy + PartialEq + 'static {
    /// The name of the Luau type, a union of the names of the variants.
    const TYPE_NAME: &'static str;

    /// Every variant, in declaration order.
    const ALL: &'static [Self];

    /// The metadata of each of [`ALL`](Self::ALL), in the same order.
    const VARIANTS: &'static [Variant];

    /// Return the declaration index of the variant.
    fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|variant| *variant == self)
            .unwrap_or_default()
    }

    /// Return the `snake_case` name of the variant.
    fn name(self) -> &'static str {
        Self::VARIANTS[self.index()].name
    }

    /// Return the label of the variant.
    fn label(self) -> &'static str {
        Self::VARIANTS[self.index()].label
    }

    /// Return the variant named `name`, in any ASCII case.
    fn from_name(name: &str) -> Option<Self> {
        Self::VARIANTS
            .iter()
            .position(|variant| variant.name.eq_ignore_ascii_case(name))
            .map(|index| Self::ALL[index])
    }
}

impl<E: ScriptEnum> ToArgValue for E {
    fn to_arg_value(self) -> ArgValue {
        ArgValue::String(self.name().to_string())
    }
}

impl<E: ScriptEnum> FromArgValue for E {
    fn from_arg_value(v: &ArgValue) -> Result<Self, CommandError> {
        let ArgValue::String(name) = v else {
            return Err(CommandError::type_mismatch("String", v));
        };
        Self::from_name(name).ok_or_else(|| {
            let names: Vec<&str> = Self::VARIANTS.iter().map(|variant| variant.name).collect();
            CommandError::conversion(format!(
                "unknown value `{name}`; expected one of {}",
                names.join(", ")
            ))
        })
    }
}

impl<E: ScriptEnum> CommandType for E {
    fn luau_ty() -> declaration::Type {
        declaration::Type::named(E::TYPE_NAME)
    }

    fn luau_decls(registry: &mut DeclRegistry<'_>) {
        if registry.begin(E::TYPE_NAME, type_name::<E>()) {
            let names = E::VARIANTS.iter().map(|variant| variant.name);
            registry.alias(declaration::Alias::new(
                E::TYPE_NAME,
                declaration::Type::literals(names),
            ));
        }
    }
}

/// Convert, parse, and declare a map keyed by strings as an argument map.
macro_rules! impl_string_map_args {
    ($($map:ident),+ $(,)?) => {
        $(
            impl<T: ToArgValue> ToArgValue for $map<String, T> {
                fn to_arg_value(self) -> ArgValue {
                    ArgValue::Map(
                        self.into_iter()
                            .map(|(k, v)| (k, v.to_arg_value()))
                            .collect(),
                    )
                }
            }

            impl<T: FromArgValue> FromArgValue for $map<String, T> {
                fn from_arg_value(v: &ArgValue) -> Result<Self, CommandError> {
                    match v {
                        ArgValue::Map(values) => values
                            .iter()
                            .map(|(k, v)| {
                                let value = T::from_arg_value(v)
                                    .map_err(|error| error.at(&format!("[{k:?}]")))?;
                                Ok((k.clone(), value))
                            })
                            .collect(),
                        other => Err(CommandError::type_mismatch(stringify!($map), other)),
                    }
                }
            }

            impl<T: CommandType> CommandType for $map<String, T> {
                fn luau_ty() -> declaration::Type {
                    declaration::Type::map(declaration::Type::String, T::luau_ty())
                }

                fn luau_decls(registry: &mut DeclRegistry<'_>) {
                    T::luau_decls(registry);
                }
            }
        )+
    };
}

impl_string_map_args!(BTreeMap, HashMap);

/// The names of Luau's own types that a type of an API could take. The other
/// one, `nil`, is a keyword.
const LUAU_TYPES: [&str; 9] = [
    "any", "boolean", "buffer", "never", "number", "string", "thread", "unknown", "vector",
];

/// The Rust type behind each Luau type name of one API.
///
/// The modules of an API share one name space, in which the last of two types
/// with one name would hide the other. Luau's own types are in it too.
pub(crate) struct TypeNames {
    /// Rust type by Luau name.
    owners: HashMap<String, &'static str>,
    /// The first name that a second type asked for, with both types.
    conflict: Option<(String, [&'static str; 2])>,
}

impl TypeNames {
    /// Return the names of an API without types.
    pub(crate) fn new() -> Self {
        Self {
            owners: LUAU_TYPES
                .map(|name| (name.to_string(), "a type of Luau"))
                .into(),
            conflict: None,
        }
    }

    /// Give `name` to the Rust type `rust`. Returns false when another type has
    /// it.
    fn claim(&mut self, name: &str, rust: &'static str) -> bool {
        let owner = *self.owners.entry(name.to_string()).or_insert(rust);
        if owner != rust {
            self.conflict
                .get_or_insert_with(|| (name.to_string(), [owner, rust]));
        }
        owner == rust
    }

    /// Keep `name` for a type that Canopy declares by hand.
    pub(crate) fn reserve(&mut self, name: &str) {
        self.claim(name, "the `canopy` module");
    }

    /// Fail when two types asked for one name.
    pub(crate) fn check(&self) -> CoreResult<()> {
        let Some((name, [first, second])) = &self.conflict else {
            return Ok(());
        };
        Err(Error::script(format!(
            "two types of the script API are named `{name}`: {first} and {second}"
        )))
    }
}

/// Registry for declaration items required by command argument and return
/// types.
///
/// Tracks in-flight named registrations so recursive and shared types
/// terminate: a type's `luau_decls` claims its name with
/// [`DeclRegistry::begin`] before recursing into field types.
pub struct DeclRegistry<'a> {
    /// Declaration-coupled native-module builder.
    builder: &'a mut module::Builder,
    /// The Rust type behind each name of the whole API.
    names: &'a mut TypeNames,
    /// Names currently being declared during this registration pass.
    seen: HashSet<declaration::Text>,
    /// Register alias names as external types that another module declares.
    extern_only: bool,
}

impl<'a> DeclRegistry<'a> {
    /// Wrap a declaration-coupled native-module builder.
    pub(crate) fn native_module(
        builder: &'a mut module::Builder,
        names: &'a mut TypeNames,
    ) -> Self {
        Self {
            builder,
            names,
            seen: HashSet::new(),
            extern_only: false,
        }
    }

    /// Wrap a builder whose dependent types another module declares.
    ///
    /// Every alias registers as an external type name, so the surface has one
    /// definition of each type.
    pub(crate) fn extern_module(
        builder: &'a mut module::Builder,
        names: &'a mut TypeNames,
    ) -> Self {
        Self {
            builder,
            names,
            seen: HashSet::new(),
            extern_only: true,
        }
    }

    /// Claim a type name for registration by the Rust type `rust`, which is its
    /// [`type_name`].
    ///
    /// Returns false when the name is already in progress, in which case the
    /// caller must skip both recursion and registration. A name that another
    /// Rust type has also returns false, and the build of the API then fails
    /// with both types.
    pub fn begin(&mut self, name: &str, rust: &'static str) -> bool {
        self.names.claim(name, rust) && self.seen.insert(name.to_string().into())
    }

    /// Registers an alias that Canopy declares by hand, and keeps its name.
    pub(crate) fn framework_alias(&mut self, alias: declaration::Alias) {
        self.names.reserve(&alias.name);
        self.alias(alias);
    }

    /// Registers an alias declaration, or its name as an external type when
    /// another module declares it.
    pub fn alias(&mut self, alias: declaration::Alias) {
        if self.extern_only {
            self.builder.extern_ty(alias.name.into_owned());
        } else {
            self.builder.alias(alias);
        }
    }

    /// Registers an external type name.
    pub fn extern_ty(&mut self, name: impl Into<declaration::Text>) {
        self.builder.extern_ty(name.into().into_owned());
    }
}

/// Render the external automation token for a node handle.
pub(crate) fn node_token(node_id: NodeId) -> String {
    format!("{node_id:?}")
}

/// Build the external automation token record for a node handle.
pub(crate) fn node_token_fields(node_id: NodeId) -> [(&'static str, String); 2] {
    [
        ("type", "NodeId".to_string()),
        ("token", node_token(node_id)),
    ]
}

/// Convert a JSON value into ArgValue for serde interop.
fn json_to_arg_value(value: JsonValue) -> Result<ArgValue, CommandError> {
    match value {
        JsonValue::Null => Ok(ArgValue::Null),
        JsonValue::Bool(value) => Ok(ArgValue::Bool(value)),
        JsonValue::Number(value) => {
            if let Some(int_value) = value.as_i64() {
                Ok(ArgValue::Int(int_value))
            } else if let Some(uint_value) = value.as_u64() {
                Ok(ArgValue::UInt(uint_value))
            } else if let Some(float_value) = value.as_f64() {
                Ok(ArgValue::Float(float_value))
            } else {
                Err(CommandError::conversion("json number out of range"))
            }
        }
        JsonValue::String(value) => Ok(ArgValue::String(value)),
        JsonValue::Array(values) => Ok(ArgValue::Array(
            values
                .into_iter()
                .map(json_to_arg_value)
                .collect::<Result<Vec<_>, _>>()?,
        )),
        JsonValue::Object(values) => {
            let mut map = BTreeMap::new();
            for (key, value) in values {
                map.insert(key, json_to_arg_value(value)?);
            }
            Ok(ArgValue::Map(map))
        }
    }
}

/// Encode a serde value into ArgValue, returning conversion errors.
pub(crate) fn serde_to_arg_value(value: impl Serialize) -> Result<ArgValue, CommandError> {
    let value =
        serde_json::to_value(value).map_err(|err| CommandError::conversion(err.to_string()))?;
    json_to_arg_value(value)
}

/// Identifier for a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CommandId(pub &'static str);

impl fmt::Display for CommandId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Canonical argument container for a command call.
#[derive(Clone, Debug, PartialEq)]
pub enum CommandArgs {
    /// Positional arguments.
    Positional(Vec<ArgValue>),
    /// Named arguments.
    Named(BTreeMap<String, ArgValue>),
}

impl Default for CommandArgs {
    fn default() -> Self {
        Self::Positional(Vec::new())
    }
}

impl From<()> for CommandArgs {
    fn from(_: ()) -> Self {
        Self::Positional(Vec::new())
    }
}

/// Identifies how a command parameter is provided.
#[derive(Clone, Copy, Debug, PartialEq, Eq, crate::ScriptEnum)]
pub enum CommandParamKind {
    /// Provided by injection.
    Injected,
    /// Provided by user arguments.
    User,
}

/// Static metadata for a type in command signatures.
#[derive(Clone, Copy, Debug)]
pub struct CommandTypeSpec {
    /// Rust type name for introspection.
    pub rust: &'static str,
    /// Luau type expression factory.
    pub ty: fn() -> declaration::Type,
    /// Declaration dependency registration function.
    pub decls: for<'a> fn(&mut DeclRegistry<'a>),
    /// Optional documentation string.
    pub doc: Option<&'static str>,
}

impl CommandTypeSpec {
    /// Returns the Luau type expression.
    pub fn luau_ty(self) -> declaration::Type {
        (self.ty)()
    }

    /// Registers declaration dependencies for this type.
    pub fn luau_decls(self, registry: &mut DeclRegistry<'_>) {
        (self.decls)(registry);
    }
}

impl PartialEq for CommandTypeSpec {
    fn eq(&self, other: &Self) -> bool {
        self.rust == other.rust && self.doc == other.doc && self.luau_ty() == other.luau_ty()
    }
}

impl Eq for CommandTypeSpec {}

/// Static metadata for a command parameter.
#[derive(Clone, Copy, Debug)]
pub struct CommandParamSpec {
    /// Parameter name for named argument binding.
    pub name: &'static str,
    /// Parameter kind.
    pub kind: CommandParamKind,
    /// Type metadata, including the parameter's documentation.
    pub ty: CommandTypeSpec,
    /// Whether the parameter is optional.
    pub optional: bool,
    /// Required event context, supplied by the injection type.
    pub requirement: Option<fn() -> Option<CommandRequirement>>,
}

impl PartialEq for CommandParamSpec {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.kind == other.kind
            && self.ty == other.ty
            && self.optional == other.optional
            && self.requirement.and_then(|f| f()) == other.requirement.and_then(|f| f())
    }
}
impl Eq for CommandParamSpec {}

/// Event context required by a command parameter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, crate::ScriptEnum)]
pub enum CommandRequirement {
    /// An originating input event.
    Event,
    /// An originating mouse event.
    Mouse,
}

/// Current command eligibility, separate from authorization and resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandStatus {
    /// The command can currently run.
    Enabled,
    /// The command cannot run, with a user-facing reason.
    Disabled(String),
}

impl CommandStatus {
    /// Return the stable scripting label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::Disabled(_) => "disabled",
        }
    }
}

/// Read-only, erased command eligibility hook.
///
/// The hook gets the arguments of the call it judges. A hook that reads them
/// decodes them as the command does; the arguments of a listing that names no
/// call are empty.
pub type StatusFn = fn(&dyn Any, &dyn ViewContext, &CommandArgs) -> CoreResult<CommandStatus>;

/// Policy for resolving a command owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandTarget {
    /// Require this exact node to own the command.
    Exact(NodeId),
    /// Search this subtree, then its ancestors.
    From(NodeId),
    /// Search from the current focus when invoked.
    Focus,
}

/// A command id, its encoded arguments, and an optional target policy.
///
/// This is the one value that names a command call: dispatch, eligibility
/// checks, bindings, and scripts all take it.
#[derive(Clone, Debug, PartialEq)]
pub struct CommandCall {
    /// Command identifier.
    pub id: CommandId,
    /// Encoded arguments.
    pub args: CommandArgs,
    /// Explicit target policy. `None` resolves from the call's origin: the
    /// dispatching node for a context, or the node where a binding wins.
    pub target: Option<CommandTarget>,
}

impl CommandCall {
    /// Bind this call to a target policy.
    #[must_use]
    pub fn with_target(mut self, target: CommandTarget) -> Self {
        self.target = Some(target);
        self
    }

    /// Return the explicit target, or a search from `origin` when the call
    /// has none.
    pub fn target_or(&self, origin: NodeId) -> CommandTarget {
        self.target.unwrap_or(CommandTarget::From(origin))
    }
}

/// A command of a host that takes the event of a widget.
///
/// A widget holds one for each event that it reports. The event carries one
/// value of type `T`, or nothing for `Callback<()>`.
/// [`derive_commands`](macro@crate::derive_commands) makes the constructor
/// `callback_<command>`, so a command that takes another value does not
/// compile. The command runs on exactly the node whose context made the
/// callback.
pub struct Callback<T> {
    /// The command.
    id: CommandId,
    /// The node that made the callback, which takes the calls.
    host: NodeId,
    /// The arguments that the host gave, by parameter name.
    bound: BTreeMap<String, ArgValue>,
    /// Encode the value of an event under the name of the parameter that takes
    /// it. `None` leaves it out.
    event: EventArg<T>,
}

/// How a callback makes an argument of the value of an event.
type EventArg<T> = fn(T) -> Option<(&'static str, ArgValue)>;

impl<T> Clone for Callback<T> {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            host: self.host,
            bound: self.bound.clone(),
            event: self.event,
        }
    }
}

impl<T> fmt::Debug for Callback<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Callback")
            .field("id", &self.id)
            .field("host", &self.host)
            .field("bound", &self.bound)
            .finish_non_exhaustive()
    }
}

impl<T> Callback<T> {
    /// Make a callback of `command` on the node of `ctx`. The derived
    /// constructors call this.
    ///
    /// Debug builds panic when that node does not own the command: it is not
    /// the host, or the widget type of the host is not registered. In release
    /// builds `Context::post` refuses the calls of such a callback.
    #[doc(hidden)]
    pub fn new<const N: usize>(
        ctx: &dyn ViewContext,
        command: &'static CommandSpec,
        bound: [(&str, ArgValue); N],
        event: EventArg<T>,
    ) -> Self {
        let host = ctx.node_id();
        debug_assert!(
            CommandResolver::for_target(ctx.core(), CommandTarget::Exact(host)).has_target(command),
            "{}",
            misplaced_callback(ctx.core(), host, command)
        );
        Self {
            id: command.id,
            host,
            bound: bound
                .into_iter()
                .map(|(name, value)| (name.to_string(), value))
                .collect(),
            event,
        }
    }

    /// Return the call that delivers `value` to the host. The widget posts it,
    /// asks for its status, or dispatches it.
    #[must_use]
    pub fn call(&self, value: T) -> CommandCall {
        let mut args = self.bound.clone();
        args.extend((self.event)(value).map(|(name, value)| (name.to_string(), value)));
        CommandCall {
            id: self.id,
            args: CommandArgs::Named(args),
            target: Some(CommandTarget::Exact(self.host)),
        }
    }
}

impl Callback<()> {
    /// Take an event of any type for a command that does not need its value.
    /// The value is dropped, and no call carries it.
    #[must_use]
    pub fn without_value<T>(self) -> Callback<T> {
        Callback {
            id: self.id,
            host: self.host,
            bound: self.bound,
            event: |_| None,
        }
    }
}

/// Say why the calls of a callback of `command` would not run on `node`, and
/// what to do about it.
///
/// Without a node that owns the command, `node` can be the host, of a type that
/// is not registered, or a part of such a host.
fn misplaced_callback(core: &Core, node: NodeId, command: &CommandSpec) -> String {
    let host = CommandResolver::for_target(core, CommandTarget::From(node))
        .resolve(command)
        .map_or_else(
            || "after `Setup::add_commands` registers the widget type of the host".to_owned(),
            |owner| core.node_path_label(owner.resolution.target()),
        );
    format!(
        "callback {} made in the context of {}, which does not own it; make it with the context \
         of its host, {host}",
        command.id,
        core.node_path_label(node)
    )
}

/// Static metadata for a command return type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandReturnSpec {
    /// Unit return.
    Unit,
    /// Non-unit return.
    Value(CommandTypeSpec),
}

/// Erased invoke function signature.
pub type InvokeFn = fn(
    target: &mut dyn Any,
    ctx: &mut dyn Context,
    args: &CommandArgs,
) -> Result<ArgValue, CommandError>;

/// Erased argument check signature.
///
/// The check applies the arity bounds and parameter conversions of the
/// command's invoke function. It needs no target, context, or call.
pub type CheckFn = fn(args: &CommandArgs) -> Result<(), CommandError>;

/// The definition of a command by one widget type.
///
/// The entrypoints take a widget of that type only. Several types can define
/// one command, such as the instances of a generic widget. Their definitions
/// then agree on everything but the entrypoints.
#[derive(Clone, Copy, Debug)]
pub struct CommandSpec {
    /// Command identifier.
    pub id: CommandId,
    /// Command name.
    pub name: &'static str,
    /// Name of the owner of the command. Dispatch routes the command to a
    /// node whose widget type registered it, whatever the node is called.
    pub owner: &'static str,
    /// Name that the author gave the command for a person, never empty. The
    /// command palette offers a command that no key runs only with a label.
    pub label: Option<&'static str>,
    /// Heading that a list of commands puts the command under, never empty.
    pub group: &'static str,
    /// Whether only Rust calls the command: the handler of an event, the answer
    /// to a question, or the command of a framework key. It runs as any other
    /// command does, but scripts and lists of commands do not have it.
    pub hidden: bool,
    /// Parameter specs.
    pub params: &'static [CommandParamSpec],
    /// Return spec.
    pub ret: CommandReturnSpec,
    /// Documentation metadata.
    pub doc: Option<&'static str>,
    /// Erased invoke entrypoint.
    pub invoke: InvokeFn,
    /// Erased argument check entrypoint.
    pub check: CheckFn,
    /// Optional read-only node eligibility hook.
    pub status: Option<StatusFn>,
}

/// Resolution of a command dispatch target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandResolution {
    /// Command targets the specified owner without searching.
    Exact {
        /// Target node ID.
        target: NodeId,
    },
    /// Command would dispatch to a node in the focus subtree.
    Subtree {
        /// Target node ID.
        target: NodeId,
    },
    /// Command would dispatch to an ancestor of focus.
    Ancestor {
        /// Target node ID.
        target: NodeId,
    },
}

/// Command availability from a given focus context.
#[derive(Clone, Debug)]
pub struct CommandAvailability {
    /// Command specification: the one that the type of the target registered,
    /// or any of them when no target exists.
    pub spec: &'static CommandSpec,
    /// Resolution if the command has a target, or `None` if no target exists.
    pub resolution: Option<CommandResolution>,
    /// Eligibility for a resolved command.
    pub status: Option<CommandStatus>,
    /// Required context absent at inspection time.
    pub missing_requirements: Vec<CommandRequirement>,
}

impl CommandResolution {
    /// Return the resolved node target.
    pub fn target(self) -> NodeId {
        match self {
            Self::Exact { target } | Self::Subtree { target } | Self::Ancestor { target } => target,
        }
    }
}

/// A command that has a target.
#[derive(Clone, Copy)]
struct ResolvedCommand {
    /// Where the command goes.
    resolution: CommandResolution,
    /// The definition that the type of the target registered, so its
    /// entrypoints take the widget of the target.
    spec: &'static CommandSpec,
}

/// Resolves command targets relative to a starting node.
///
/// A node takes the commands that its widget type registered, whatever the node
/// is called. A node whose type registered none is never a target.
pub(crate) struct CommandResolver<'a> {
    /// Core tree and command registry.
    core: &'a Core,
    /// Starting node for command dispatch.
    start: NodeId,
    /// Explicit target resolution policy.
    target: CommandTarget,
}

impl<'a> CommandResolver<'a> {
    /// Construct a resolver for an explicit target policy.
    pub(crate) fn for_target(core: &'a Core, target: CommandTarget) -> Self {
        let start = match target {
            CommandTarget::Exact(node) | CommandTarget::From(node) => node,
            CommandTarget::Focus => core.focus.unwrap_or(core.root),
        };
        Self {
            core,
            start,
            target,
        }
    }

    /// Return whether a command has a target that dispatch would use.
    pub(crate) fn has_target(&self, command: &CommandSpec) -> bool {
        self.resolve(command).is_some()
    }

    /// Resolve a command to the target dispatch would use, and to the
    /// definition that the type of the target registered.
    fn resolve(&self, command: &CommandSpec) -> Option<ResolvedCommand> {
        let commands = &self.core.commands;
        self.find(|node| commands.definition(node.widget_type, command))
            .map(|(resolution, spec)| ResolvedCommand { resolution, spec })
    }

    /// Resolve the node that takes the commands of `owner`.
    pub(crate) fn resolve_owner(&self, owner: &str) -> Option<CommandResolution> {
        let commands = &self.core.commands;
        self.find(|node| (commands.owner_of(node.widget_type) == Some(owner)).then_some(()))
            .map(|(resolution, ())| resolution)
    }

    /// Return a node that has the name of `owner` and whose type registered no
    /// commands, where the target policy looks for a target.
    fn unregistered(&self, owner: &str) -> Option<NodeId> {
        let commands = &self.core.commands;
        self.find(|node| {
            (node.name == owner && commands.owner_of(node.widget_type).is_none()).then_some(())
        })
        .map(|(resolution, ())| resolution.target())
    }

    /// Return the first node that `accept` takes under the target policy, with
    /// what it took. A search prefers the subtree over the ancestors.
    ///
    /// A search skips a hidden node, and everything under it: a widget the
    /// user cannot see offers nothing to act on. So a command whose only
    /// owner is hidden has no target, and a binding to it is dormant until the
    /// owner shows. An exact target names its node outright, whether or not
    /// the node shows.
    fn find<T>(&self, accept: impl Fn(&Node) -> Option<T>) -> Option<(CommandResolution, T)> {
        if let CommandTarget::Exact(target) = self.target {
            let taken = accept(self.core.nodes.get(target)?)?;
            return Some((CommandResolution::Exact { target }, taken));
        }
        if !self.core.nodes.contains_key(self.start) {
            return None;
        }

        let mut stack = vec![self.start];
        while let Some(node_id) = stack.pop() {
            let node = &self.core.nodes[node_id];
            if node.hidden {
                continue;
            }
            if let Some(taken) = accept(node) {
                return Some((CommandResolution::Subtree { target: node_id }, taken));
            }
            for child in node.children.iter().rev() {
                stack.push(*child);
            }
        }

        let mut current = self.core.nodes[self.start].parent;
        while let Some(node_id) = current {
            let node = &self.core.nodes[node_id];
            if !node.hidden
                && let Some(taken) = accept(node)
            {
                return Some((CommandResolution::Ancestor { target: node_id }, taken));
            }
            current = node.parent;
        }

        None
    }

    /// Return availability for every registered command, judged with no
    /// arguments.
    pub(crate) fn availability(&self) -> CoreResult<Vec<CommandAvailability>> {
        let args = CommandArgs::Positional(Vec::new());
        self.core
            .commands
            .iter()
            .map(|(_, spec)| self.availability_for(spec, &args))
            .collect()
    }

    /// Inspect one command, judged with `args`, using the same resolution and
    /// eligibility rules.
    pub(crate) fn availability_for(
        &self,
        spec: &'static CommandSpec,
        args: &CommandArgs,
    ) -> CoreResult<CommandAvailability> {
        let resolved = self.resolve(spec);
        let status = match resolved {
            Some(resolved) => Some(status_at(self.core, resolved, args)?),
            None => None,
        };
        Ok(CommandAvailability {
            spec: resolved.map_or(spec, |resolved| resolved.spec),
            resolution: resolved.map(|resolved| resolved.resolution),
            status,
            missing_requirements: missing_requirements(self.core, spec),
        })
    }
}

/// The CommandNode trait is implemented by widgets to expose commands.
pub trait CommandNode {
    /// Return a list of commands for this node, which all name one owner and
    /// have entrypoints that take a widget of this type.
    fn commands() -> &'static [&'static CommandSpec]
    where
        Self: Sized;
}

impl CommandSpec {
    /// Return whether two definitions agree on the contract of a command:
    /// everything that a caller, a script, or a listing reads. The entrypoints,
    /// the eligibility hook included, belong to the type that each definition
    /// is for, and do not count.
    fn agrees(&self, other: &Self) -> bool {
        self.id == other.id
            && self.name == other.name
            && self.owner == other.owner
            && self.label == other.label
            && self.group == other.group
            && self.hidden == other.hidden
            && self.params == other.params
            && self.ret == other.ret
            && self.doc == other.doc
    }

    /// Return the first sentence of the documentation, on one line and without
    /// its period.
    pub(crate) fn summary(&self) -> Option<String> {
        let paragraph = self
            .doc?
            .lines()
            .map(str::trim)
            .take_while(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let sentence = paragraph.split(". ").next()?.trim_end_matches('.');
        (!sentence.is_empty()).then(|| sentence.to_string())
    }

    /// Build a call to this command with no arguments.
    pub fn call(&self) -> CommandCall {
        self.call_with(())
    }

    /// Build a call to this command.
    pub fn call_with(&self, args: impl Into<CommandArgs>) -> CommandCall {
        CommandCall {
            id: self.id,
            args: args.into(),
            target: None,
        }
    }
}

/// The commands that widget types registered.
///
/// Several types can register one command, such as the instances of a generic
/// widget. The set then holds one contract for the command, on which they all
/// agree, and the definition of each type.
#[derive(Clone, Debug, Default)]
pub(crate) struct CommandSet {
    /// Contract of each command by id: the definition that came first. Its
    /// entrypoints take one widget type only, so a call never runs them from
    /// here, but takes the definition of the type that it reaches.
    contracts: BTreeMap<&'static str, &'static CommandSpec>,
    /// Definitions of each widget type that registered some. A list is never
    /// empty, and its definitions all name one owner.
    types: foldhash::HashMap<TypeId, &'static [&'static CommandSpec]>,
}

impl CommandSet {
    /// Add the commands of a widget type atomically.
    ///
    /// Another type can have registered a command already, when the two
    /// definitions agree on its contract. A repeated type is a no-op. A
    /// conflicting or invalid definition, or a type whose commands name
    /// several owners, leaves the set unchanged.
    pub fn add<T: CommandNode + 'static>(&mut self) -> Result<(), CommandError> {
        let specs = T::commands();
        let Some(first) = specs.first() else {
            return Ok(());
        };
        if let Some(stray) = specs.iter().find(|spec| spec.owner != first.owner) {
            return Err(CommandError::InvalidCommand {
                id: stray.id.0.to_string(),
                message: format!(
                    "owner `{}` is not the owner `{}` of the type's other commands",
                    stray.owner, first.owner
                ),
            });
        }
        self.check_specs(specs)?;
        for spec in specs {
            self.contracts.entry(spec.id.0).or_insert(spec);
        }
        self.types.insert(TypeId::of::<T>(), specs);
        Ok(())
    }

    /// Return the owner of the commands that a widget type registered, or
    /// `None` for a type that registered none.
    fn owner_of(&self, widget_type: TypeId) -> Option<&'static str> {
        self.types.get(&widget_type).map(|specs| specs[0].owner)
    }

    /// Return the definition of `command` that a widget type registered.
    fn definition(
        &self,
        widget_type: TypeId,
        command: &CommandSpec,
    ) -> Option<&'static CommandSpec> {
        let specs = *self.types.get(&widget_type)?;
        if specs[0].owner != command.owner {
            return None;
        }
        specs.iter().copied().find(|spec| spec.id == command.id)
    }

    /// Return the argument checks of the types that registered `command`.
    ///
    /// The types agree on the parameters, but the conversion of a generic one
    /// can differ: one type takes a `u32` where another takes a `u64`.
    pub(crate) fn checks(&self, command: &CommandSpec) -> Vec<CheckFn> {
        self.types
            .keys()
            .filter_map(|widget_type| self.definition(*widget_type, command))
            .map(|spec| spec.check)
            .collect()
    }

    /// Check each command of one widget type, and check that it agrees with
    /// the contract that the set holds.
    fn check_specs(&self, specs: &[&'static CommandSpec]) -> Result<(), CommandError> {
        let mut ids = HashSet::with_capacity(specs.len());
        for spec in specs {
            validate_command_spec(spec)?;
            let agrees = self.get(spec.id.0).is_none_or(|known| known.agrees(spec));
            if !agrees || !ids.insert(spec.id) {
                return Err(CommandError::ConflictingCommand {
                    id: spec.id.0.to_string(),
                });
            }
        }
        Ok(())
    }

    /// Get the contract of a command by id.
    pub fn get(&self, id: &str) -> Option<&'static CommandSpec> {
        self.contracts.get(id).copied()
    }

    /// Get the contract of a command by id, or fail with
    /// [`CommandError::UnknownCommand`].
    pub(crate) fn require(&self, id: &str) -> Result<&'static CommandSpec, CommandError> {
        self.get(id)
            .ok_or_else(|| CommandError::UnknownCommand { id: id.to_string() })
    }

    /// Iterate over the definitions of all widget types, in no order.
    pub(crate) fn definitions(&self) -> impl Iterator<Item = &'static CommandSpec> + '_ {
        self.types.values().flat_map(|specs| specs.iter().copied())
    }

    /// Iterate over the contracts of all commands.
    pub fn iter(&self) -> impl Iterator<Item = (&'static str, &'static CommandSpec)> + '_ {
        self.contracts.iter().map(|(k, v)| (*k, *v))
    }
}

/// Validate the static metadata for one command before registry mutation.
fn validate_command_spec(spec: &CommandSpec) -> Result<(), CommandError> {
    if spec.id.0.is_empty() || spec.name.is_empty() {
        return Err(CommandError::InvalidCommand {
            id: spec.id.0.to_string(),
            message: "command id and name must not be empty".to_string(),
        });
    }
    let mut words = spec.label.into_iter().chain([spec.group]);
    if words.any(|words| words.trim().is_empty()) {
        return Err(CommandError::InvalidCommand {
            id: spec.id.0.to_string(),
            message: "command label and group must not be empty".to_string(),
        });
    }
    let mut names = HashSet::with_capacity(spec.params.len());
    for param in spec.params {
        if param.name.is_empty() || !names.insert(param.name) {
            return Err(CommandError::InvalidCommand {
                id: spec.id.0.to_string(),
                message: format!("invalid or duplicate parameter name `{}`", param.name),
            });
        }
    }
    Ok(())
}

/// Error type for command dispatch and conversion.
#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    /// Unknown command identifier.
    #[error("unknown command: {id}")]
    UnknownCommand {
        /// Requested command id.
        id: String,
    },

    /// Two types registered a command ID with different contracts, or one type
    /// registered it twice.
    #[error("conflicting command definition: {id}")]
    ConflictingCommand {
        /// Conflicting command id.
        id: String,
    },

    /// Static command metadata is invalid.
    #[error("invalid command definition {id}: {message}")]
    InvalidCommand {
        /// Invalid command id.
        id: String,
        /// Validation failure.
        message: String,
    },

    /// No matching target found for a node-routed command.
    #[error("no target node found for command {id} (owner {owner})")]
    NoTarget {
        /// Requested command id.
        id: String,
        /// Name of the owner that no node has.
        owner: String,
    },

    /// A node handle no longer points at a live node.
    #[error("the node handle is no longer valid")]
    InvalidNode {
        /// Stale node id.
        id: NodeId,
    },

    /// An exact target does not own the requested node command.
    #[error("the target node does not own command {id} (expected owner {expected})")]
    WrongOwner {
        /// Requested command identifier.
        id: String,
        /// Requested exact node.
        node: NodeId,
        /// Required owner name.
        expected: String,
    },

    /// A node has the name of the command's owner, but the application did not
    /// register the commands of its widget type.
    #[error(
        "the target node is called `{owner}`, but its widget type registered no commands, so it \
         does not take {id}; `Setup::add_commands` registers a type"
    )]
    UnregisteredType {
        /// Requested command identifier.
        id: String,
        /// Node that the call reached.
        node: NodeId,
        /// Name of the owner, and of the node.
        owner: String,
    },

    /// Eligibility changed or the command was already disabled.
    #[error("command {id} is disabled: {reason}")]
    Disabled {
        /// Requested command identifier.
        id: String,
        /// Current disabled reason.
        reason: String,
    },
    /// Incorrect number of arguments.
    #[error("arity mismatch: expected {expected}, got {got}")]
    ArityMismatch {
        /// Expected positional argument count.
        expected: usize,
        /// Actual positional argument count.
        got: usize,
    },

    /// Missing named argument.
    #[error("missing named argument: {name}")]
    MissingNamedArg {
        /// Parameter name.
        name: String,
    },

    /// Unknown named argument.
    #[error("unknown named argument: {name}; allowed: {allowed:?}")]
    UnknownNamedArg {
        /// Provided name.
        name: String,
        /// Allowed names.
        allowed: Vec<&'static str>,
    },

    /// Type mismatch error.
    #[error("type mismatch for parameter `{param}`: expected {expected}, got {got}")]
    TypeMismatch {
        /// Path of the value: the parameter name, and the place in it, such as
        /// `items[2].name`.
        param: String,
        /// Expected type.
        expected: &'static str,
        /// Provided type.
        got: String,
    },

    /// Missing injected value.
    #[error("missing injected value for parameter `{param}`: expected {expected}")]
    MissingInjected {
        /// Parameter name.
        param: String,
        /// Expected injected type.
        expected: &'static str,
    },

    /// Conversion error.
    #[error("conversion error for parameter `{param}`: {message}")]
    Conversion {
        /// Path of the value, as in [`TypeMismatch`](Self::TypeMismatch).
        param: String,
        /// Error message.
        message: String,
    },

    /// The entrypoint of a command got a widget of another type than its own.
    #[error("command target type mismatch")]
    TargetTypeMismatch,

    /// The failure of a command's own code, which speaks for itself.
    #[error(transparent)]
    Exec(Box<dyn StdError + Send + Sync>),
}

impl CommandError {
    /// Return the stable script-visible category of this failure.
    pub(crate) fn script_kind(&self) -> ScriptErrorKind {
        match self {
            Self::UnknownCommand { .. } => ScriptErrorKind::UnknownCommand,
            Self::ConflictingCommand { .. } => ScriptErrorKind::ConflictingCommand,
            Self::InvalidCommand { .. } => ScriptErrorKind::InvalidCommand,
            Self::NoTarget { .. } => ScriptErrorKind::NoTarget,
            Self::InvalidNode { .. } => ScriptErrorKind::InvalidNode,
            Self::WrongOwner { .. } => ScriptErrorKind::WrongOwner,
            Self::UnregisteredType { .. } => ScriptErrorKind::UnregisteredType,
            Self::Disabled { .. } => ScriptErrorKind::DisabledCommand,
            Self::ArityMismatch { .. } => ScriptErrorKind::ArityMismatch,
            Self::MissingNamedArg { .. } => ScriptErrorKind::MissingNamedArgument,
            Self::UnknownNamedArg { .. } => ScriptErrorKind::UnknownNamedArgument,
            Self::TypeMismatch { .. } => ScriptErrorKind::TypeMismatch,
            Self::MissingInjected { .. } => ScriptErrorKind::MissingInjected,
            Self::Conversion { .. } => ScriptErrorKind::Conversion,
            Self::TargetTypeMismatch => ScriptErrorKind::TargetTypeMismatch,
            // A broken runtime keeps its kind, so that a script binding that
            // raises it ends the run, as the command does without a script.
            Self::Exec(_) => match self.source_error().map(Error::script_kind) {
                Some(ScriptErrorKind::Internal) => ScriptErrorKind::Internal,
                _ => ScriptErrorKind::CommandExecution,
            },
        }
    }

    /// Return the canopy error that a command's own code failed with. A
    /// failure of the dispatch, and an error of another type, have none.
    pub(crate) fn source_error(&self) -> Option<&Error> {
        match self {
            Self::Exec(source) => source.downcast_ref(),
            _ => None,
        }
    }

    /// Preserve a command implementation's concrete error as the execution
    /// source.
    #[doc(hidden)]
    pub fn execution(error: impl StdError + Send + Sync + 'static) -> Self {
        Self::Exec(Box::new(error))
    }

    /// Put `segment` in front of the path of the value that this error is
    /// about, and return the error. An error about no value stays as it is.
    ///
    /// Each value that holds others adds the place of the one that failed: the
    /// name of a field, or an index in brackets. So `at("name")`, then
    /// `at("[2]")`, then `at("items")` gives the path `items[2].name`.
    #[must_use]
    pub fn at(mut self, segment: &str) -> Self {
        if let Self::TypeMismatch { param, .. }
        | Self::MissingInjected { param, .. }
        | Self::Conversion { param, .. } = &mut self
        {
            if !param.is_empty() && !param.starts_with('[') {
                param.insert(0, '.');
            }
            param.insert_str(0, segment);
        }
        self
    }

    #[doc(hidden)]
    pub fn conversion(message: impl Into<String>) -> Self {
        Self::Conversion {
            param: String::new(),
            message: message.into(),
        }
    }

    #[doc(hidden)]
    pub fn type_mismatch(expected: &'static str, got: &ArgValue) -> Self {
        Self::TypeMismatch {
            param: String::new(),
            expected,
            got: got.kind_name().to_string(),
        }
    }
}

/// Seals [`Inject`]: the command derive selects injected parameters by type
/// name, so only Canopy's own implementations can take part.
mod sealed {
    use super::{Event, MouseEvent};

    /// Marker implemented only for Canopy's injectable types.
    pub trait Inject {}

    impl Inject for Event {}
    impl Inject for MouseEvent {}
    impl<T: Inject> Inject for Option<T> {}
}

/// A command parameter that Canopy supplies from the current event instead
/// of the caller.
///
/// The implementations are [`Event`], [`MouseEvent`], and an `Option` of
/// either. The trait is sealed.
pub trait Inject: sealed::Inject + Sized {
    /// Required event context, if this injection depends on one.
    fn requirement() -> Option<CommandRequirement> {
        None
    }

    /// Inject a value from the context, or `None` when the context has none.
    fn inject(ctx: &dyn Context) -> Option<Self>;
}

impl<T> Inject for Option<T>
where
    T: Inject,
{
    fn requirement() -> Option<CommandRequirement> {
        T::requirement()
    }

    fn inject(ctx: &dyn Context) -> Option<Self> {
        Some(T::inject(ctx))
    }
}

impl Inject for MouseEvent {
    fn requirement() -> Option<CommandRequirement> {
        Some(CommandRequirement::Mouse)
    }
    fn inject(ctx: &dyn Context) -> Option<Self> {
        ctx.current_mouse_event()
    }
}

impl Inject for Event {
    fn requirement() -> Option<CommandRequirement> {
        Some(CommandRequirement::Event)
    }
    fn inject(ctx: &dyn Context) -> Option<Self> {
        ctx.current_event().cloned()
    }
}

/// The fields of the table that a derived record decodes from.
#[doc(hidden)]
pub struct RecordFields<'a> {
    /// Values by field name. An empty array has none.
    values: Option<&'a BTreeMap<String, ArgValue>>,
}

impl<'a> RecordFields<'a> {
    /// Read `value` as the table of the record named `record`, which has the
    /// fields `names` and no other.
    ///
    /// A script writes an empty table and an empty list alike, so an empty
    /// array is a table with no field.
    pub fn new(
        record: &'static str,
        names: &[&str],
        value: &'a ArgValue,
    ) -> Result<Self, CommandError> {
        let values = match value {
            ArgValue::Map(values) => Some(values),
            ArgValue::Array(items) if items.is_empty() => None,
            other => return Err(CommandError::type_mismatch(record, other)),
        };
        let stray = values
            .into_iter()
            .flat_map(BTreeMap::keys)
            .find(|name| !names.contains(&name.as_str()));
        if let Some(stray) = stray {
            return Err(CommandError::conversion(format!(
                "unknown field `{stray}`; expected one of {}",
                names.join(", ")
            )));
        }
        Ok(Self { values })
    }

    /// Decode the field `name`. An absent field is nil, which only a type such
    /// as `Option` takes.
    pub fn required<T: FromArgValue>(&self, name: &str) -> Result<T, CommandError> {
        match self.get(name) {
            Some(value) => T::from_arg_value(value),
            None => T::from_arg_value(&ArgValue::Null)
                .map_err(|_| CommandError::conversion("missing field")),
        }
        .map_err(|error| error.at(name))
    }

    /// Decode the field `name`, or take the default of its type when it is
    /// absent or nil.
    pub fn or_default<T: FromArgValue + Default>(&self, name: &str) -> Result<T, CommandError> {
        self.get(name).map_or_else(
            || Ok(T::default()),
            |value| T::from_arg_value(value).map_err(|error| error.at(name)),
        )
    }

    /// Return the value of the field `name`, unless it is absent or nil.
    fn get(&self, name: &str) -> Option<&'a ArgValue> {
        self.values?
            .get(name)
            .filter(|value| **value != ArgValue::Null)
    }
}

/// Normalize named argument keys for lookup.
#[doc(hidden)]
pub fn normalize_key(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c == '-' {
                '_'
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect()
}

#[doc(hidden)]
pub fn normalize_named_args<'a>(
    args: &'a BTreeMap<String, ArgValue>,
    allowed: &'static [&'static str],
) -> Result<HashMap<String, &'a ArgValue>, CommandError> {
    let mut normalized = HashMap::new();
    for (key, value) in args {
        let normalized_key = normalize_key(key);
        if !allowed
            .iter()
            .any(|allowed_key| normalize_key(allowed_key) == normalized_key)
        {
            return Err(CommandError::UnknownNamedArg {
                name: key.clone(),
                allowed: allowed.to_vec(),
            });
        }
        if normalized.contains_key(&normalized_key) {
            return Err(CommandError::conversion(format!(
                "duplicate named argument after normalization: {key}"
            )));
        }
        normalized.insert(normalized_key, value);
    }
    Ok(normalized)
}

/// Resolve and invoke a call. A call without a target resolves from
/// `origin`.
pub(crate) fn dispatch(
    core: &mut Core,
    origin: NodeId,
    call: &CommandCall,
) -> Result<ArgValue, CommandError> {
    let mut scope = core.enter_dispatch();
    let result = dispatch_inner(&mut scope, call.target_or(origin), call);
    let completion = scope.finish(result.is_ok());
    let value = result?;
    completion.map_err(CommandError::execution)?;
    Ok(value)
}

/// Resolve and check a call that runs later, as [`dispatch`] would now.
///
/// The command must exist, its node arguments must be live, its target must
/// resolve, and its arguments must convert as the type of the target takes
/// them. A call without a target resolves from `origin`. The command's status
/// is not read, because its owner can still be borrowed.
pub(crate) fn resolve_posted(
    core: &Core,
    origin: NodeId,
    call: &CommandCall,
) -> Result<NodeId, CommandError> {
    let command = core.commands.require(call.id.0)?;
    validate_node_args(core, &call.args)?;
    let resolver = CommandResolver::for_target(core, call.target_or(origin));
    let resolved = checked_resolution(&resolver, command)?;
    (resolved.spec.check)(&call.args)?;
    Ok(resolved.resolution.target())
}

/// Invoke one command inside an established completion boundary.
fn dispatch_inner(
    core: &mut Core,
    target: CommandTarget,
    call: &CommandCall,
) -> Result<ArgValue, CommandError> {
    let command = core.commands.require(call.id.0)?;
    validate_node_args(core, &call.args)?;
    let resolved = checked_resolution(&CommandResolver::for_target(core, target), command)?;
    dispatch_resolved(core, resolved, &call.args)
}

/// Resolve a command, or say why it has no target: a stale start, a widget
/// whose type is not registered, a wrong exact owner, or no owner at all.
fn checked_resolution(
    resolver: &CommandResolver<'_>,
    command: &CommandSpec,
) -> Result<ResolvedCommand, CommandError> {
    if !resolver.core.nodes.contains_key(resolver.start) {
        return Err(CommandError::InvalidNode { id: resolver.start });
    }
    if let Some(resolved) = resolver.resolve(command) {
        return Ok(resolved);
    }
    let id = command.id.0.to_string();
    let owner = command.owner.to_string();
    Err(
        match (resolver.unregistered(command.owner), resolver.target) {
            (Some(node), _) => CommandError::UnregisteredType { id, node, owner },
            (None, CommandTarget::Exact(node)) => CommandError::WrongOwner {
                id,
                node,
                expected: owner,
            },
            (None, CommandTarget::From(_) | CommandTarget::Focus) => {
                CommandError::NoTarget { id, owner }
            }
        },
    )
}

/// Report an unavailable call target as disabled without hiding hook
/// failures. A call without a target resolves from `origin`.
pub(crate) fn command_status(
    core: &Core,
    origin: NodeId,
    call: &CommandCall,
) -> CoreResult<CommandStatus> {
    let resolver = CommandResolver::for_target(core, call.target_or(origin));
    let resolved = core
        .commands
        .require(call.id.0)
        .and_then(|command| checked_resolution(&resolver, command));
    match resolved {
        Ok(resolved) => status_at(core, resolved, &call.args),
        Err(error) => Ok(CommandStatus::Disabled(error.to_string())),
    }
}

/// Run the optional read-only hook of a resolved command on its target, for a
/// call with `args`.
fn status_at(
    core: &Core,
    resolved: ResolvedCommand,
    args: &CommandArgs,
) -> CoreResult<CommandStatus> {
    let Some(status) = resolved.spec.status else {
        return Ok(CommandStatus::Enabled);
    };
    let node = resolved.resolution.target();
    core.with_widget(
        node,
        WidgetOperation::access("command status"),
        |widget, core| status(widget as &dyn Any, &CoreViewContext::new(core, node), args),
    )?
}

/// Find required injections absent from the current event.
fn missing_requirements(core: &Core, spec: &CommandSpec) -> Vec<CommandRequirement> {
    let event = core.current_event();
    let mut missing = Vec::new();
    for requirement in spec
        .params
        .iter()
        .filter(|p| !p.optional)
        .filter_map(|p| p.requirement.and_then(|f| f()))
    {
        let present = match requirement {
            CommandRequirement::Event => event.is_some(),
            CommandRequirement::Mouse => matches!(event, Some(Event::Mouse(_))),
        };
        if !present && !missing.contains(&requirement) {
            missing.push(requirement);
        }
    }
    missing
}

/// Run a resolved command on its target.
fn dispatch_resolved(
    core: &mut Core,
    resolved: ResolvedCommand,
    args: &CommandArgs,
) -> Result<ArgValue, CommandError> {
    let spec = resolved.spec;
    core.with_widget_ctx(resolved.resolution.target(), |widget, ctx| {
        if let Some(status) = spec.status
            && let CommandStatus::Disabled(reason) =
                status(widget as &dyn Any, ctx, args).map_err(CommandError::execution)?
        {
            return Err(CommandError::Disabled {
                id: spec.id.0.to_string(),
                reason,
            });
        }
        (spec.invoke)(widget as &mut dyn Any, ctx, args)
    })
    .map_err(CommandError::execution)?
}

/// Validate every node handle carried by a call before command code sees it.
fn validate_node_args(core: &Core, args: &CommandArgs) -> Result<(), CommandError> {
    match args {
        CommandArgs::Positional(values) => {
            for value in values {
                validate_node_arg(core, value)?;
            }
        }
        CommandArgs::Named(values) => {
            for value in values.values() {
                validate_node_arg(core, value)?;
            }
        }
    }
    Ok(())
}

/// Validate every node handle reachable from a dynamic argument value.
fn validate_node_arg(core: &Core, value: &ArgValue) -> Result<(), CommandError> {
    match value {
        ArgValue::Node(id) if !core.nodes.contains_key(*id) => {
            Err(CommandError::InvalidNode { id: *id })
        }
        ArgValue::Array(values) => {
            for value in values {
                validate_node_arg(core, value)?;
            }
            Ok(())
        }
        ArgValue::Map(values) => {
            for value in values.values() {
                validate_node_arg(core, value)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use serde::{Serialize, ser};

    use super::*;
    use crate::{Widget, core::id::testing_node_id, error::Error};

    struct StatusOwner;

    impl Widget for StatusOwner {}

    /// Fail inside eligibility to distinguish callback errors from resolution.
    fn failed_status(
        _widget: &dyn Any,
        _view: &dyn ViewContext,
        _args: &CommandArgs,
    ) -> CoreResult<CommandStatus> {
        Err(Error::Invalid("eligibility hook failed".into()))
    }

    static FAILING_STATUS: CommandSpec = CommandSpec {
        id: CommandId("status_owner.action"),
        name: "action",
        owner: "status_owner",
        label: Some("Label"),
        group: "Group",
        hidden: false,
        params: &[],
        ret: CommandReturnSpec::Unit,
        doc: None,
        invoke: registry_invoke,
        check: registry_check,
        status: Some(failed_status),
    };

    static FAILING_COMMANDS: &[&CommandSpec] = &[&FAILING_STATUS];

    impl CommandNode for StatusOwner {
        fn commands() -> &'static [&'static CommandSpec] {
            FAILING_COMMANDS
        }
    }

    #[test]
    fn command_status_disables_resolution_failures_but_preserves_hook_errors() -> CoreResult<()> {
        let mut core = Core::new();
        core.commands.add::<StatusOwner>()?;
        let owner = core.create_detached(StatusOwner)?;
        let missing = core.create_detached(StatusOwner)?;
        core.remove_subtree(missing)?;
        let call = FAILING_STATUS.call();
        let context = CoreViewContext::new(&core, core.root);
        assert!(matches!(
            context.command_status(&call.clone().with_target(CommandTarget::Exact(missing)))?,
            CommandStatus::Disabled(_)
        ));
        assert!(matches!(
            context.command_status(&call.clone().with_target(CommandTarget::Exact(core.root)))?,
            CommandStatus::Disabled(_)
        ));
        assert!(
            matches!(context.command_status(&call.with_target(CommandTarget::Exact(owner))), Err(Error::Invalid(message)) if message == "eligibility hook failed")
        );
        let unknown = CommandCall {
            id: CommandId("unknown.action"),
            args: CommandArgs::default(),
            target: Some(CommandTarget::Exact(owner)),
        };
        assert!(matches!(
            context.command_status(&unknown)?,
            CommandStatus::Disabled(_)
        ));
        Ok(())
    }

    fn registry_invoke(
        _target: &mut dyn Any,
        _ctx: &mut dyn Context,
        _args: &CommandArgs,
    ) -> Result<ArgValue, CommandError> {
        Ok(ArgValue::Null)
    }

    fn registry_check(_args: &CommandArgs) -> Result<(), CommandError> {
        Ok(())
    }

    static REGISTRY_A: CommandSpec = CommandSpec {
        id: CommandId("registry.a"),
        name: "a",
        owner: "registry",
        label: Some("Label"),
        group: "Group",
        hidden: false,
        params: &[],
        ret: CommandReturnSpec::Unit,
        doc: Some("a"),
        invoke: registry_invoke,
        check: registry_check,
        status: None,
    };
    static REGISTRY_A_CONFLICT: CommandSpec = CommandSpec {
        id: CommandId("registry.a"),
        name: "a",
        owner: "registry",
        label: Some("Label"),
        group: "Group",
        hidden: false,
        params: &[],
        ret: CommandReturnSpec::Unit,
        doc: Some("conflict"),
        invoke: registry_invoke,
        check: registry_check,
        status: None,
    };
    static REGISTRY_A_RENAMED: CommandSpec = CommandSpec {
        label: Some("Other label"),
        ..REGISTRY_A
    };
    static REGISTRY_A_MOVED: CommandSpec = CommandSpec {
        group: "Other group",
        ..REGISTRY_A
    };
    static REGISTRY_A_HIDDEN: CommandSpec = CommandSpec {
        hidden: true,
        ..REGISTRY_A
    };
    static REGISTRY_A_UNLABELED: CommandSpec = CommandSpec {
        label: None,
        ..REGISTRY_A
    };
    static UNNAMED: CommandSpec = CommandSpec {
        label: Some(""),
        ..REGISTRY_A
    };
    static REGISTRY_B: CommandSpec = CommandSpec {
        id: CommandId("registry.b"),
        name: "b",
        owner: "registry",
        label: Some("Label"),
        group: "Group",
        hidden: false,
        params: &[],
        ret: CommandReturnSpec::Unit,
        doc: None,
        invoke: registry_invoke,
        check: registry_check,
        status: None,
    };

    /// Implement `CommandNode` for a new type with these commands.
    macro_rules! command_type {
        ($name:ident, $doc:literal, $($spec:expr),+) => {
            #[doc = $doc]
            struct $name;

            impl CommandNode for $name {
                fn commands() -> &'static [&'static CommandSpec] {
                    static COMMANDS: &[&CommandSpec] = &[$(&$spec),+];
                    COMMANDS
                }
            }
        };
    }

    command_type!(OnlyA, "Has one command.", REGISTRY_A);
    command_type!(Forward, "Has two commands.", REGISTRY_A, REGISTRY_B);
    command_type!(Reverse, "Lists them last first.", REGISTRY_B, REGISTRY_A);
    command_type!(
        Conflict,
        "Documents a command in other words.",
        REGISTRY_B,
        REGISTRY_A_CONFLICT
    );
    command_type!(Renamed, "Has another label.", REGISTRY_A_RENAMED);
    command_type!(Moved, "Has another group.", REGISTRY_A_MOVED);
    command_type!(Hidden, "Hides a command.", REGISTRY_A_HIDDEN);
    command_type!(Unlabeled, "Has no label.", REGISTRY_A_UNLABELED);
    command_type!(Unnamed, "Has an empty label.", UNNAMED);
    command_type!(Twice, "Names one command twice.", REGISTRY_B, REGISTRY_B);
    command_type!(TwoOwners, "Names two owners.", REGISTRY_A, FAILING_STATUS);

    #[test]
    fn a_type_registers_all_of_its_commands_or_none() -> Result<(), CommandError> {
        let mut commands = CommandSet::default();
        commands.add::<OnlyA>()?;
        for error in [
            commands.add::<Conflict>().unwrap_err(),
            commands.add::<Twice>().unwrap_err(),
            commands.add::<Renamed>().unwrap_err(),
            commands.add::<Unlabeled>().unwrap_err(),
            commands.add::<Moved>().unwrap_err(),
            commands.add::<Hidden>().unwrap_err(),
        ] {
            assert!(matches!(error, CommandError::ConflictingCommand { .. }));
        }
        assert!(matches!(
            commands.add::<Unnamed>(),
            Err(CommandError::InvalidCommand { .. })
        ));
        assert!(commands.get("registry.b").is_none());
        assert_eq!(commands.owner_of(TypeId::of::<Conflict>()), None);

        commands.add::<Reverse>()?;
        commands.add::<Reverse>()?;
        assert!(commands.get("registry.a").is_some());
        assert!(commands.get("registry.b").is_some());
        assert_eq!(commands.iter().count(), 2);
        Ok(())
    }

    #[test]
    fn a_type_answers_only_for_the_commands_that_it_registered() -> Result<(), CommandError> {
        let mut commands = CommandSet::default();
        commands.add::<OnlyA>()?;
        commands.add::<Forward>()?;
        let ids = |widget_type| {
            [&REGISTRY_A, &REGISTRY_B, &FAILING_STATUS].map(|command| {
                commands
                    .definition(widget_type, command)
                    .map(|spec| spec.id.0)
            })
        };
        assert_eq!(ids(TypeId::of::<OnlyA>()), [Some("registry.a"), None, None]);
        assert_eq!(
            ids(TypeId::of::<Forward>()),
            [Some("registry.a"), Some("registry.b"), None]
        );
        assert_eq!(ids(TypeId::of::<Reverse>()), [None, None, None]);
        assert_eq!(commands.checks(&REGISTRY_A).len(), 2);
        assert_eq!(commands.checks(&REGISTRY_B).len(), 1);
        Ok(())
    }

    #[test]
    fn a_type_owns_its_commands_under_one_name() -> Result<(), CommandError> {
        let mut commands = CommandSet::default();
        assert!(matches!(
            commands.add::<TwoOwners>(),
            Err(CommandError::InvalidCommand { .. })
        ));
        assert_eq!(commands.iter().count(), 0);
        assert_eq!(commands.owner_of(TypeId::of::<TwoOwners>()), None);

        commands.add::<StatusOwner>()?;
        assert_eq!(
            commands.owner_of(TypeId::of::<StatusOwner>()),
            Some("status_owner")
        );
        Ok(())
    }

    #[test]
    fn command_availability_is_independent_of_registration_order() {
        let mut forward = Core::new();
        forward.commands.add::<Forward>().unwrap();
        let mut reverse = Core::new();
        reverse.commands.add::<Reverse>().unwrap();

        let forward_ids = CommandResolver::for_target(&forward, CommandTarget::From(forward.root))
            .availability()
            .unwrap()
            .into_iter()
            .map(|item| item.spec.id.0)
            .collect::<Vec<_>>();
        let reverse_ids = CommandResolver::for_target(&reverse, CommandTarget::From(reverse.root))
            .availability()
            .unwrap()
            .into_iter()
            .map(|item| item.spec.id.0)
            .collect::<Vec<_>>();
        assert_eq!(forward_ids, vec!["registry.a", "registry.b"]);
        assert_eq!(reverse_ids, forward_ids);
    }

    #[test]
    fn int_range_checks() {
        let value = ArgValue::Int(i64::from(i32::MAX));
        assert_eq!(i32::from_arg_value(&value).unwrap(), i32::MAX);
        let overflow = ArgValue::Int(i64::from(i32::MAX) + 1);
        let err = i32::from_arg_value(&overflow).unwrap_err();
        assert!(matches!(err, CommandError::Conversion { .. }));
    }

    #[test]
    fn float_range_checks() {
        let value = ArgValue::Float(f64::from(f32::MAX));
        assert!(f32::from_arg_value(&value).is_ok());
        let overflow = ArgValue::Float(f64::from(f32::MAX) * 2.0);
        let err = f32::from_arg_value(&overflow).unwrap_err();
        assert!(matches!(err, CommandError::Conversion { .. }));
    }

    #[test]
    fn option_null_maps_to_none() {
        let value = ArgValue::Null;
        let out: Option<i32> = Option::from_arg_value(&value).unwrap();
        assert!(out.is_none());
    }

    #[test]
    fn serde_arg_reports_errors() {
        struct BadSerde;

        impl Serialize for BadSerde {
            fn serialize<S>(&self, _: S) -> Result<S::Ok, S::Error>
            where
                S: serde::Serializer,
            {
                Err(ser::Error::custom("nope"))
            }
        }

        let err = serde_to_arg_value(BadSerde).unwrap_err();
        assert!(matches!(err, CommandError::Conversion { .. }));
    }

    #[test]
    fn uint_arg_round_trip() {
        let value = ArgValue::UInt(u64::MAX);
        let json = value.to_external_json_value().unwrap();
        let out = json_to_arg_value(json).unwrap();
        assert_eq!(out, value);
    }

    #[test]
    fn a_node_handle_is_a_token_in_external_json() {
        let value = ArgValue::Node(testing_node_id());
        let json = value.to_external_json_value().unwrap();
        assert_eq!(json["type"], JsonValue::String("NodeId".to_string()));
        assert!(json["token"].is_string());
    }

    #[test]
    fn a_shared_string_crosses_as_a_string_does() {
        let shared: Arc<str> = "row 界".into();
        let value = shared.clone().to_arg_value();
        assert_eq!(value, "row 界".to_arg_value());
        assert_eq!(Arc::<str>::from_arg_value(&value).unwrap(), shared);
        let refused = |error: CommandError| error.to_string();
        assert_eq!(
            Arc::<str>::from_arg_value(&ArgValue::Int(1)).map_err(refused),
            Err(refused(
                String::from_arg_value(&ArgValue::Int(1)).unwrap_err()
            ))
        );
        assert_eq!(Arc::<str>::luau_ty(), String::luau_ty());
    }

    #[test]
    fn an_error_names_the_path_of_its_value() {
        let path = |error: CommandError| match error {
            CommandError::Conversion { param, .. } | CommandError::TypeMismatch { param, .. } => {
                param
            }
            other => panic!("not an error about a value: {other}"),
        };
        let nested = CommandError::conversion("bad")
            .at("name")
            .at("[2]")
            .at("items");
        assert_eq!(path(nested), "items[2].name");

        let list = Vec::<Vec<bool>>::from_arg_value(&ArgValue::Array(vec![
            ArgValue::Array(vec![]),
            ArgValue::Array(vec![ArgValue::Bool(true), ArgValue::Int(1)]),
        ]));
        assert_eq!(path(list.unwrap_err()), "[2][2]");

        let map = BTreeMap::<String, bool>::from_arg_value(&ArgValue::Map(BTreeMap::from([(
            "a.b".to_string(),
            ArgValue::Null,
        )])));
        assert_eq!(path(map.unwrap_err().at("flags")), "flags[\"a.b\"]");

        let arity = CommandError::ArityMismatch {
            expected: 1,
            got: 0,
        };
        assert!(matches!(
            arity.at("items"),
            CommandError::ArityMismatch { .. }
        ));
    }

    #[test]
    fn serde_arg_encodes_large_unsigned_values() {
        let value = (i64::MAX as u64) + 1;
        let encoded = serde_to_arg_value(value).unwrap();
        assert_eq!(encoded, ArgValue::UInt(value));
    }
}
