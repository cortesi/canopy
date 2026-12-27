//! Save only the publication behind the preceding output marker.

use std::{
    fs::File,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use canopy::{
    Canopy,
    error::{self, Error},
    render::ScreenCapture,
    script::AutomationHandle,
};
use serde::{Deserialize, Serialize};

use crate::help;

/// Receiver colors from the runner that configured the terminal.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Palette {
    /// Default foreground.
    fg: String,
    /// Default background.
    bg: String,
    /// ANSI-16 or all 256 entries, in terminal order.
    indexed: Vec<String>,
}

/// Profile measured independently at the terminal.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Profile {
    /// Columns and rows.
    grid: [u32; 2],
    /// Width and height of one physical cell.
    pitch: [u16; 2],
    /// Expected Canopy session mode.
    mode: String,
    /// Default and indexed colors.
    palette: Palette,
}

/// Sent after the runner has observed the APC and captured the GPU surface.
#[derive(Deserialize)]
pub struct Request {
    /// Name of the action that emitted the marker.
    snapshot: String,
    /// Geometry and colors of the calibrated receiver.
    #[serde(flatten)]
    profile: Profile,
}

/// One action in flight. The controller accepts no second action until
/// its receipt has been saved and acknowledged.
pub struct Pending {
    /// Action whose publication we are waiting for.
    pub action: String,
    /// Publication visible during the action callback.
    pub before: u64,
}

/// Data obtained in a read-only automation turn.
#[derive(Serialize)]
struct Frame {
    /// Newly observed publication number.
    frame_id: u64,
    /// The unmodified public capture.
    capture: ScreenCapture,
    /// The original index of each foreground and background, if any.
    /// Resolved RGB alone cannot distinguish a palette entry from a literal.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    text_indices: Vec<[Option<u8>; 2]>,
    /// Whether SGR colors were emitted.
    color: bool,
    /// Screen coordinates of measured controls in the fixture.
    layout: help::Geometry,
}

impl Frame {
    /// Observe the published frame. Neither prepare nor render during a read.
    fn read(app: &Canopy, profile: &Profile) -> error::Result<Self> {
        let frame = app
            .snapshot()
            .ok_or_else(|| Error::Invalid("missing publication".into()))?;
        let features = app.frame_features();
        let grid = [frame.size().w, frame.size().h];
        let pitch = features.pitch.map(|(w, h)| [w, h]);
        let mode = format!("{:?}", frame.frame_mode);
        if profile.grid != grid || Some(profile.pitch) != pitch || profile.mode != mode {
            return Err(Error::Invalid(format!(
                "expected {profile:?}, got grid={grid:?} pitch={pitch:?} mode={mode}"
            )));
        }
        let mut text_indices: Vec<_> = frame
            .buffer
            .cells()
            .iter()
            .map(|c| [c.style.fg.palette_index(), c.style.bg.palette_index()])
            .collect();
        if !features.color || text_indices.iter().all(|pair| *pair == [None; 2]) {
            text_indices.clear();
        }
        Ok(Self {
            frame_id: frame.frame_id.0,
            capture: frame.buffer.capture(),
            text_indices,
            color: features.color,
            layout: help::geometry(&frame),
        })
    }
}

/// Validate a single publication, including no-op and intervening turns.
fn check_id(pending: &Pending, observed: u64) -> Result<()> {
    let expected = pending.before + u64::from(pending.action != "idle");
    ensure!(
        observed == expected,
        "{}: expected frame {expected}, got {observed}",
        pending.action
    );
    Ok(())
}

/// Only runner-created action folders directly inside the run are eligible.
fn destination(dir: &Path, action: &str) -> Result<PathBuf> {
    ensure!(
        !action.is_empty()
            && action
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "invalid action"
    );
    let folder = dir.join(action).canonicalize()?;
    ensure!(
        folder.parent() == Some(dir),
        "capture folder outside the run"
    );
    Ok(folder.join("frame.json"))
}

/// The envelope keeps receiver-specific information out of the Luau API.
#[derive(Serialize)]
struct Envelope<'a> {
    /// Action that triggered this publication.
    action: &'a str,
    /// Publication seen before the action.
    before_frame_id: u64,
    /// Measured geometry and colors.
    #[serde(flatten)]
    profile: &'a Profile,
    /// The observed frame and layout.
    #[serde(flatten)]
    frame: Frame,
}

/// Capture policy for one runner-controlled session.
pub struct Session {
    /// Canonical run directory.
    dir: PathBuf,
    /// First validated calibration. These scenes have a fixed viewport.
    profile: Option<Profile>,
    /// Last frame acknowledged by the runner.
    last: Option<u64>,
    /// Action waiting for a marker and a read.
    pending: Option<Pending>,
}

impl Session {
    /// The runner owns this directory and all per-action subdirectories.
    pub fn new(dir: &Path) -> Result<Self> {
        ensure!(dir.is_absolute(), "capture directory must be absolute");
        Ok(Self {
            dir: dir.canonicalize()?,
            profile: None,
            last: None,
            pending: None,
        })
    }

    /// Reject a second update or clean shutdown while waiting for a read.
    pub fn ready(&self) -> Result<()> {
        ensure!(
            self.pending.is_none(),
            "expected snapshot before next action"
        );
        Ok(())
    }

    /// Register the update after the callback but before returning its marker.
    pub fn begin(&mut self, pending: Pending) -> Result<()> {
        self.ready()?;
        ensure!(
            self.last.is_none_or(|id| id == pending.before),
            "unexpected paint before {}",
            pending.action
        );
        self.pending = Some(pending);
        Ok(())
    }

    /// Return only the path over the socket. The runner owns the saved file.
    pub fn save(&mut self, app: &AutomationHandle, request: Request) -> Result<PathBuf> {
        let action = request.snapshot;
        let pending = self.pending.take().context("snapshot without action")?;
        ensure!(pending.action == action, "snapshot for wrong action");
        let path = destination(&self.dir, &action)?;
        let profile = request.profile;
        ensure!(
            self.profile
                .as_ref()
                .is_none_or(|previous| *previous == profile),
            "calibration changed"
        );
        let actual = profile.clone();
        let frame = app.request(move |app| Frame::read(app, &actual))?;
        check_id(&pending, frame.frame_id)?;
        self.last = Some(frame.frame_id);
        let envelope = Envelope {
            action: &action,
            before_frame_id: pending.before,
            profile: &profile,
            frame,
        };
        let mut writer = BufWriter::new(File::create_new(&path)?);
        serde_json::to_writer(&mut writer, &envelope)?;
        writer.flush()?;
        self.profile = Some(profile);
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use canopy::{
        geom::Size, input::mouse::FrameFeatures, layout::FrameMode, testing::harness::Harness,
    };

    use super::*;

    #[test]
    fn a_read_requires_exactly_the_expected_publication() {
        let mut pending = Pending {
            action: "help".into(),
            before: 9,
        };
        assert!(check_id(&pending, 9).is_err());
        assert!(check_id(&pending, 10).is_ok());
        assert!(check_id(&pending, 11).is_err());
        pending.action = "idle".into();
        assert!(check_id(&pending, 9).is_ok());
        assert!(check_id(&pending, 10).is_err());
    }

    #[test]
    fn reading_the_acknowledged_layout_does_not_prepare_another_frame() -> Result<()> {
        let mut app = help::app(false)?;
        app.set_frame_mode(FrameMode::Precise);
        app.set_frame_features(FrameFeatures {
            color: true,
            pitch: Some((17, 37)),
        });
        let fixture = Harness::from_canopy(app, Size::new(80, 24))?;
        let mut profile = Profile {
            grid: [80, 24],
            pitch: [17, 37],
            mode: "Precise".into(),
            palette: Palette {
                fg: "#ffffff".into(),
                bg: "#282c34".into(),
                indexed: vec!["#000000".into(); 16],
            },
        };
        let before = fixture.canopy.snapshot().expect("snapshot");
        let frame = Frame::read(&fixture.canopy, &profile)?;
        assert_eq!(frame.frame_id, before.frame_id.0);
        assert_eq!(frame.capture, before.buffer.capture());
        profile.pitch[0] = 18;
        assert!(Frame::read(&fixture.canopy, &profile).is_err());
        profile.pitch[0] = 17;
        profile.mode = "Glyphs".into();
        assert!(Frame::read(&fixture.canopy, &profile).is_err());
        profile.mode = "Precise".into();
        profile.grid[1] = 25;
        assert!(Frame::read(&fixture.canopy, &profile).is_err());
        assert_eq!(
            fixture.canopy.snapshot().expect("unchanged").frame_id,
            before.frame_id
        );
        Ok(())
    }
}
