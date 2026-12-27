//! Canopy: A terminal UI library.
//!
//! Canopy is a terminal UI library for building interactive applications.
//! It provides an arena-based widget system with focus management, styling,
//! and event handling.
//!
//! # Quick Start
//!
//! The main entry points are:
//! - [`Canopy`] - The core application state
//! - [`Widget`] - The trait implemented by all widgets
//! - [`Context`] - The mutation API available to widgets
//!
//! # Module Organization
//!
//! - [`input`] - Events, bindings, intents, modals, and route analysis
//! - [`tree`] - Slots, identities, and focus traversal
//! - [`layout`] - Layout, views, scrolling, and reveals
//! - [`render`] - The widget renderer, frame buffers, and backends
//! - [`runtime`] - Turns, published frames, polls, wakes, and notices
//! - [`script`] - Luau evaluation, automation, and fixtures
//! - [`commands`] - Command definition, arguments, and dispatch
//! - [`desktop`] - The clipboard and the browser that a widget acts on
//! - [`error`] - The error and result types
//! - [`icon`] - Native image icon descriptors and provider trait
//! - [`path`] - Node names and path matching
//! - [`status`] - Status items that a widget exposes for a status line
//! - [`style`] - Styles, palettes, themes, and effects
//! - [`terminal`] - The interactive terminal run loop
//! - [`text`] - Text measurement, wrapping, and segmentation
//! - [`geom`] - Geometry primitives (Rect, Point, Size, etc.)

// Allow derive macros to reference `canopy::` from within this crate
extern crate self as canopy;

// Internal core module - re-export specific items below
mod core;

// `canopy::geom` is the app-facing path to the geometry crate.
pub use canopy_geom as geom;
pub mod layout;
pub(crate) mod widget;

pub(crate) use core::backend;
// The trait has the name of its derive, so one `use` brings both.
pub use core::commands::ScriptEnum;
#[cfg(any(test, feature = "testing"))]
pub use core::testing;
// The app-author root: the application, widgets, contexts, and node handles.
pub use core::{
    Canopy, CanopyBuilder, ChangeOutcome, Context, Delivery, NodeId, Register, Setup, TypedId,
    ViewContext, WidgetStamp, path::NodeName,
};
// App-author modules used by widget implementations and derive output.
pub use core::{commands, desktop, error, icon, path, script, status, style, text};

// Internal module paths used across the crate.
pub(crate) use crate::core::change::{ChangeSet, Invalidation};

/// Input: events, bindings and their tiers, intents, modals, and what the
/// route does with a key.
pub mod input {
    pub use crate::core::{
        canopy::{RouteTraceEntry, RouteTraceKind},
        event::{Event, key, mouse},
        help::{AvailableBinding, BindingCommand, BindingSnapshot, BindingTarget},
        inputmap::{
            BindingAction, BindingActionKind, BindingId, BindingOptions, BindingPhase, BindingTier,
            FrameworkBindingGroup, InputSpec, Intent, IntentName, IntentSpec, KeyTable, NavIntent,
        },
        keyroute::{
            KeyDispatchDivergence, KeyExpectation, KeyRouteExplanation, KeyRouteStep, RouteOutcome,
            RouteWinner, StepBinding,
        },
        modal_session::{ModalSession, Opened},
        world::modal::{ModalOptions, ModalToken},
    };
}

/// Tree structure: slots, identities, and focus traversal.
pub mod tree {
    pub use crate::core::{
        context::{ChildSlot, FocusDirection, FocusScope},
        node::NodeIdentity,
    };
}

/// The runtime: turns, published frames, polls and wakes, and notices.
pub mod runtime {
    pub use crate::core::{
        canopy::{FrameId, TurnError, TurnInput, TurnOutcome},
        frame_session::{
            FrameFallback, FrameMouse, FramePitchSource, FramePreference, FrameProbe, FrameSession,
            ProbeSource,
        },
        frame_trace::{FrameCaption, FrameCell, FrameCellTrace, FrameContent, FrameNeighbor},
        notice::{
            Failure, Notice, NoticeId, NoticeLevel, NoticeLog, NoticePost, NoticeSource,
            TOAST_LIMIT,
        },
        slot::{CancelToken, Job, SlotClosed, SlotReceiver, SlotSender, request_slot},
        snapshot::{FrameInfo, FrameSnapshot, NodeSnapshot, WidgetSemantics},
        wake::{NodeWakeHandle, PollLifetime, WakeOutcome, WakeSender, wake_channel},
        watch::Watch,
        worker::{Replies, WakeOnExit, Worker},
    };
}

/// Rendering: the widget renderer, frame buffers, backends, cursors, and
/// motion.
pub mod render {
    pub use itty_protocol::{Arms, Direction, Pitch, Quadrant, SnappedBand};

    pub use crate::core::{
        canopy::MotionSettings,
        cursor,
        render::{
            EdgeRole, EdgeStroke, Glyphs, GraphicId, GraphicPlacement, GraphicsCapabilities,
            MAX_PLACEHOLDER_DIM, NopBackend, Outline, PLACEHOLDER_CHAR, Pattern, Render,
            RenderBackend, Side, diacritic_to_index, index_to_diacritic,
        },
        termbuf::{
            BorderRun, CaptureGraphic, CaptureRun, CaptureStyle, CapturedJunction, Cell,
            RenderLimits, ScreenCapture, TermBuf,
        },
    };
}

/// Interactive terminal run-loop integration.
pub mod terminal {
    pub use crate::core::{
        backend::crossterm::{InterruptPolicy, RunOptions, runloop},
        canopy::InterruptHook,
    };
}

// Re-export derive macros
pub use canopy_derive::{ScriptEnum, ScriptRecord, command, derive_commands};
// Re-export the widget trait, what a parent says about a child, the event
// outcome, and the mount
pub use widget::{Child, EventOutcome, Mount, Widget};
