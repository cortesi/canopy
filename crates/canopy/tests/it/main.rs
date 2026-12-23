//! The canopy integration test binary.
//!
//! Cargo builds one crate per file directly under `tests/`, and every one of
//! them links the Luau-bearing library. Keeping a single root here keeps that
//! to one link step. The conventional `it/main.rs` root resolves its
//! modules from the same directory.

/// API capture path checks.
mod api_capture;
/// Name and layer integration tests of a child.
mod child;
/// Command dispatch, argument, and error integration tests.
mod commands;
/// Shared native and adapter contract trace.
mod contracts;
/// Focus traversal integration tests.
mod focus;
/// Text that scripts find on the screen, and input that they send.
mod input_script;
/// Layout integration tests.
mod layout;
/// Tracked Luau source typecheck test.
mod luau_check;
/// Node render integration tests.
mod node_render;
/// Mount hook integration tests.
mod on_mount;
/// Records and enums that cross between Rust and Luau.
mod records;
/// Commands that scripts run on a target.
mod run_script;
/// Luau scripting framework and command integration tests.
mod script;
/// Screens that scripts record for a gallery.
mod shot_script;
/// State of the application that scripts set, read, and seed.
mod state_script;
/// Callback completion and deferred teardown integration tests.
mod teardown;
/// Tree traversal and hit-testing integration tests.
mod tree;
/// Native mutation and publication integration tests.
mod turn;
/// Viewport scrolling integration tests.
mod viewport;

/// Scoped script lookup integration tests.
mod semantic_script;

/// Immutable script observation integration tests.
mod snapshot_script;
