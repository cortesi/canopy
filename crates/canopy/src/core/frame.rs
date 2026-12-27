use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How the session paints frames and accepts pointer input.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
    crate::ScriptEnum,
)]
#[serde(rename_all = "snake_case")]
pub enum FrameMode {
    /// Rules occupy text cells. This is the default for headless sessions.
    #[default]
    Glyphs,
    /// Rules lie on cell edges. A track reserves a cell for pointer input.
    Gutters,
    /// Rules and track targets both lie on cell edges.
    Precise,
}
