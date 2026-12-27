//! How the current terminal or headless preview chose its frame geometry.

use itty_protocol::Features;
use serde::{Serialize, Serializer};

use crate::{core::Core, layout::FrameMode, render::GraphicsCapabilities};

/// Cell size shared by headless composition and the session readout.
pub(crate) const REFERENCE_PITCH: (u16, u16) = (17, 37);

/// The application's choice for a live terminal. It cannot enable a feature
/// the terminal did not report or the user disabled on startup.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, crate::ScriptEnum)]
#[serde(rename_all = "snake_case")]
pub enum FramePreference {
    /// Use the latest negotiated mode, subject to the startup policy.
    #[default]
    Auto,
    /// Temporarily draw frames with text, preserving the mouse encoding.
    Glyphs,
}

/// Why the session chose glyphs. A widget can still choose glyphs locally.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameFallback {
    /// The application requested glyphs.
    Requested,
    /// The command line disabled native frames.
    Startup,
    /// No terminating primary device attributes reply arrived.
    IncompleteProbe,
    /// The host did not acknowledge every required border feature.
    MissingFeature,
    /// No exact, usable cell size was available.
    UnusablePitch,
}

/// The origin of the cell dimensions used for frame geometry.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FramePitchSource {
    /// The headless reference cell.
    Reference,
    /// A size supplied explicitly by a headless host.
    Configured,
    /// A cell-size reply from the terminal.
    Report,
    /// The window's pixel size divided exactly by the grid size.
    Window,
    /// An estimate might suffice for graphics, but cannot position a rule.
    #[default]
    Unavailable,
}

/// Most recent terminal discovery transaction.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameProbe {
    /// No terminal.
    Headless,
    /// First acquisition of the terminal.
    Activation,
    /// Full discovery after suspension.
    Resume,
    /// Discovery after a grid or font size change.
    Resize,
}

/// Whether a set of capabilities was measured in the latest transaction.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeSource {
    /// Supplied by a headless host.
    Synthetic,
    /// No query was sent.
    Unprobed,
    /// Queried in this transaction. A reply may be absent.
    Fresh,
    /// Kept from activation or resume.
    Retained,
}

/// Current input encoding, independent of a temporary frame preference.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameMouse {
    /// Headless input can be injected in either unit.
    Synthetic,
    /// The terminal reports cells.
    Cells,
    /// The terminal reports pixels.
    Pixels,
    /// Tracking would be unsafe with this pitch and encoding.
    Disabled,
}

/// The effective frame policy and the facts behind it. This describes the
/// host, independently of any widget's local decision to draw glyphs.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct FrameSession {
    /// The geometry currently used by layout and painting.
    pub mode: FrameMode,
    /// Whether this is a simulated session.
    pub headless: bool,
    /// The active application preference.
    pub preference: FramePreference,
    /// Whether the startup options disabled frame discovery.
    pub forced_glyphs: bool,
    /// Reason for using glyphs, if any.
    pub fallback: Option<FrameFallback>,
    /// Exact cell width and height in device pixels.
    #[serde(serialize_with = "serialize_pitch")]
    pub pitch: Option<(u16, u16)>,
    /// How the exact pitch was established.
    pub pitch_source: FramePitchSource,
    /// Last negotiation, or headless preview.
    pub probe: FrameProbe,
    /// Whether a DA1 reply ended the latest discovery batch.
    pub complete: Option<bool>,
    /// Origin of the border features.
    pub borders_probe: ProbeSource,
    /// Origin of the initial SGR and pixel mode reports.
    pub mouse_probe: ProbeSource,
    /// Origin of the Kitty graphics capabilities, excluding cell size.
    pub graphics_probe: ProbeSource,
    /// Acknowledged border features, including partial support.
    pub features: Option<Features>,
    /// Actual input unit after the latest mode selection.
    pub mouse: FrameMouse,
    /// Initial mode 1006 report, retained through resize.
    pub sgr: Option<u8>,
    /// Initial mode 1016 report, retained through resize.
    pub pixels: Option<u8>,
    /// Result of the latest pixel confirmation, absent if not attempted.
    pub pixel_confirmed: Option<bool>,
    /// Whether color output is enabled.
    pub color: bool,
    /// Kitty support and the possibly approximate cell size used by images.
    pub graphics: GraphicsCapabilities,
    /// Verified Kitty local temporary file transfers.
    pub kitty_local_temp_file: bool,
    /// Verified Kitty shared memory transfers.
    pub kitty_shared_memory: bool,
}

/// Name the two axes for scripts, retaining the host tuple in Rust.
fn serialize_pitch<S: Serializer>(
    pitch: &Option<(u16, u16)>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Pitch {
        width: u16,
        height: u16,
    }
    pitch
        .map(|(width, height)| Pitch { width, height })
        .serialize(serializer)
}

/// A request made by a widget during a turn, applied before painting.
#[derive(Clone, Copy)]
pub(crate) enum FrameRequest {
    /// A preference on a negotiated terminal.
    Live(FramePreference),
    /// An explicit simulated geometry.
    Preview(FrameMode),
}

/// Keep automatic mode intact while an application temporarily uses glyphs.
#[derive(Default)]
pub(crate) struct FramePolicy {
    /// The live terminal's automatic selection. Absent for headless hosts.
    pub(crate) host: Option<FrameSession>,
    /// Active live preference, preserved through resize and resume.
    pub(crate) preference: FramePreference,
    /// The last request in a turn wins.
    pub(crate) pending: Option<FrameRequest>,
}

impl FramePolicy {
    /// Apply only a restriction. Input units and probe results stay intact.
    fn resolve(&self, mut host: FrameSession) -> FrameSession {
        host.preference = self.preference;
        if self.preference == FramePreference::Glyphs {
            host.mode = FrameMode::Glyphs;
            host.fallback = Some(FrameFallback::Requested);
        }
        host
    }

    /// Read the current selection without forcing a paint or a probe.
    pub(crate) fn session(&self, core: &Core) -> FrameSession {
        if let Some(host) = self.host {
            return self.resolve(host);
        }
        let glyphs = core.frame_mode == FrameMode::Glyphs;
        let configured = core.frame_features.pitch;
        FrameSession {
            mode: core.frame_mode,
            headless: true,
            preference: if glyphs {
                FramePreference::Glyphs
            } else {
                FramePreference::Auto
            },
            forced_glyphs: false,
            fallback: glyphs.then_some(FrameFallback::Requested),
            pitch: Some(configured.unwrap_or(REFERENCE_PITCH)),
            pitch_source: if configured.is_some() {
                FramePitchSource::Configured
            } else {
                FramePitchSource::Reference
            },
            probe: FrameProbe::Headless,
            complete: None,
            borders_probe: ProbeSource::Synthetic,
            mouse_probe: ProbeSource::Synthetic,
            graphics_probe: ProbeSource::Synthetic,
            features: Some(Features::ALL),
            mouse: FrameMouse::Synthetic,
            sgr: None,
            pixels: None,
            pixel_confirmed: None,
            color: core.frame_features.color,
            graphics: core.graphics,
            kitty_local_temp_file: false,
            kitty_shared_memory: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CanopyBuilder, error::Result, geom::Size, input::mouse::FrameFeatures, runtime::TurnInput,
    };

    #[test]
    fn headless_preview_is_synthetic_and_commits_only_the_final_choice() -> Result<()> {
        let mut canopy = CanopyBuilder::new().build()?;
        canopy.set_screen_size(Size::new(20, 8))?;
        canopy.turn(TurnInput::Prepare)?;
        let initial = canopy.frame_session();
        assert!(initial.headless);
        assert_eq!(initial.pitch, Some(REFERENCE_PITCH));
        assert_eq!(initial.pitch_source, FramePitchSource::Reference);
        assert_eq!(initial.mouse, FrameMouse::Synthetic);
        assert_eq!(initial.borders_probe, ProbeSource::Synthetic);
        assert_eq!(initial.complete, None);
        canopy.with_root_context(|ctx| {
            assert!(ctx.set_frame_preference(FramePreference::Glyphs).is_err());
            ctx.set_frame_preview(FrameMode::Glyphs)?;
            ctx.set_frame_preview(FrameMode::Gutters)?;
            assert_eq!(ctx.frame_session(), initial);
            Ok(())
        })?;
        assert!(canopy.turn(TurnInput::Prepare)?.frame.is_some());
        assert_eq!(canopy.frame_mode(), FrameMode::Gutters);
        canopy.set_frame_features(FrameFeatures {
            pitch: Some((11, 23)),
            color: false,
        });
        let configured = canopy.frame_session();
        assert_eq!(configured.pitch, Some((11, 23)));
        assert_eq!(configured.pitch_source, FramePitchSource::Configured);
        assert!(!configured.color);
        Ok(())
    }
}
