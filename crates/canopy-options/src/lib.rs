//! Declared options for Canopy applications.
//!
//! A struct that derives [`OptionGroup`] declares a group of options: each
//! field is a leaf, such as a bool, an integer, a text, a choice, a set, an
//! order, or a list, or a nested group. A [`Store`] merges the defaults, the
//! global option file, the local option files, and the live values of a run.
//! The [`Options`] widget owns the `options` script commands, and opens a panel
//! that shows and changes every option. A [`Follower`] applies the changes to
//! the values that a widget shows.
//!
//! `docs/options.md` in the Canopy repository describes how an application
//! uses options, and the todo example uses them.

extern crate self as canopy_options;

mod file;
mod follow;
mod model;
mod option_files;
mod panel;
mod path;
mod stock;
mod store;
#[cfg(test)]
mod tests;
mod widget;

pub use canopy_options_derive::{OptionEnum, OptionGroup};
pub use file::{Scope, default_document};
pub use follow::Follower;
pub use model::{
    FieldMeta, Group, IntLeaf, Item, Kind, Leaf, LeafValue, Limits, OptionField, OptionGroup,
    Order, RESERVED_KEYS, Schema, Set, SetError, Value, assert_group, assert_int, assert_leaf,
    check_range, enum_from_value, enum_kind, enum_to_value, group_item, join_path, leaf_changed,
    leaf_get, leaf_item, leaf_set,
};
pub use option_files::{FileSearch, OPTIONS_FILE, OptionFiles};
pub use path::{AnyPath, GroupPath, LeafPath};
pub use store::{Changes, OptionsHandle, Snapshot, Store};
pub use widget::Options;
