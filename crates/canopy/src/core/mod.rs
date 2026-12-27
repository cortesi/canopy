//! Core types and traits for the Canopy terminal UI library.

/// Backend implementations.
pub mod backend;
/// Command definition and dispatch.
pub mod commands;
pub mod cursor;
pub mod desktop;
/// Debug dump utilities.
pub mod dump;
/// Core error types.
pub mod error;
/// Input event types.
pub mod event;
/// Named, reproducible application fixtures.
pub mod fixture;
/// Adaptive cell and edge frame geometry.
pub mod frame;
pub mod frame_session;
/// Per-cell frame diagnostics.
pub mod frame_trace;
/// Image icon descriptors and provider trait.
pub mod icon;
/// Node data and arena structures.
pub mod node;
/// Recoverable failures reported while the application keeps running.
pub mod notice;
/// Path and traversal helpers.
pub mod path;
/// Rendering interfaces.
pub mod render;
/// Scripting support.
pub mod script;
/// Immutable frame observations.
pub mod snapshot;
pub mod status;
/// Styling and color helpers.
pub mod style;
/// Testing utilities.
#[cfg(any(test, feature = "testing"))]
pub mod testing;
/// View management.
pub mod view;

/// Core Canopy application implementation.
pub mod canopy;
/// Accepted mutation outcomes.
pub mod change;
/// Core context traits and implementations.
pub mod context;
/// Help snapshot API.
pub mod help;
/// Node ID types.
pub mod id;
/// Input mapping.
pub mod inputmap;
pub mod keyroute;
/// An owner's record of the one modal it has open.
pub mod modal_session;
/// Polling utilities.
pub mod poll;
/// Consumer-aware binding selection.
mod select;
/// Single-slot request boxes for workers.
pub mod slot;
/// Terminal buffer types.
pub mod termbuf;
/// Text utilities.
pub mod text;
/// Lifetime-bound worker notifications.
pub mod wake;
/// Shared values that wake their readers.
pub mod watch;
/// Widget slot borrowing and extraction guards.
mod widget_access;
/// Background workers that serve the newest request and wake their owner.
pub mod worker;
/// World state and layout integration.
pub mod world;

// Public exports from internal modules
pub use canopy::{Canopy, CanopyBuilder, Register, Setup};
pub use change::ChangeOutcome;
pub use context::{Context, Delivery, ViewContext};
pub use id::{NodeId, TypedId, WidgetStamp};
pub use world::Core;
