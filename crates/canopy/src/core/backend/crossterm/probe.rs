//! Bounded discovery through the same ordered reader that delivers user input.

use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::PathBuf,
    process,
    sync::atomic::{AtomicU64, Ordering},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use itty_protocol::Features;
use xterm::{
    event::session::{Input, Probe, Replies},
    style, terminal,
};

use super::RunOptions;
use crate::{
    render::GraphicsCapabilities,
    runtime::{FrameFallback, FramePitchSource},
};

/// Monotonic suffix for temporary probe files and shm objects.
static PROBE_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Capabilities discovered by the startup terminal probe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ProbeResult {
    /// Initial mouse mode replies, retained across resize and confirmation.
    pub(super) modes: MouseModes,
    /// Features verified before DA1, including partial support.
    pub(super) features: Option<Features>,
    /// Only a measured pitch is safe to decode mouse reports.
    pub(super) pitch: Option<Pitch>,
    /// How the exact cell dimensions were obtained.
    pub(super) pitch_source: FramePitchSource,
    /// True for a discovery or resize batch completed by DA1.
    pub(super) complete: bool,
    /// Graphics capabilities exposed to Canopy layouts and widgets.
    pub(super) capabilities: GraphicsCapabilities,
    /// True when the terminal verified local `t=t` temp-file transfers over
    /// the same filesystem.
    pub(super) kitty_local_temp_file: bool,
    /// True when the terminal verified POSIX shared-memory (`t=s`) transfers.
    pub(super) kitty_shared_memory: bool,
}

/// Initial DECRPM replies for the two SGR encodings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct MouseModes {
    /// Mode 1006.
    pub(super) sgr: Option<u8>,
    /// Mode 1016.
    pub(super) pixels: Option<u8>,
}

/// Remove a probe temp file if the terminal did not consume and unlink it.
struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        drop(fs::remove_file(&self.0));
    }
}

/// Unlink a probe POSIX shared-memory object if the terminal did not consume
/// it.
#[cfg(unix)]
struct ShmGuard(String);

#[cfg(unix)]
impl Drop for ShmGuard {
    fn drop(&mut self) {
        use rustix::shm;
        shm::unlink(&self.0).ok();
    }
}

/// Create a 3-byte 1x1 RGB24 POSIX shared-memory probe object whose name fits
/// within macOS's 31-byte `PSHMNAMLEN` ceiling.
#[cfg(unix)]
fn create_shm_probe() -> Option<ShmGuard> {
    use core::ptr;

    use rustix::{
        fs::ftruncate,
        mm::{MapFlags, ProtFlags, mmap, munmap},
        shm::{self, Mode, OFlags},
    };

    let pid = process::id();
    for _ in 0..8 {
        let seq = PROBE_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let name = format!("/cgp-{pid}-{seq}");
        let Ok(fd) = shm::open(
            &name,
            OFlags::CREATE | OFlags::EXCL | OFlags::RDWR,
            Mode::RUSR | Mode::WUSR,
        ) else {
            continue;
        };
        if ftruncate(&fd, 3).is_err() {
            shm::unlink(&name).ok();
            return None;
        }
        // SAFETY: `fd` is a freshly created 3-byte shared-memory object; we
        // map 3 writable bytes, copy the 1x1 RGB pixel, and immediately unmap.
        let mapped = unsafe {
            mmap(
                ptr::null_mut(),
                3,
                ProtFlags::WRITE,
                MapFlags::SHARED,
                &fd,
                0,
            )
        };
        let Ok(addr) = mapped else {
            shm::unlink(&name).ok();
            return None;
        };
        // SAFETY: `addr` points to a valid 3-byte writable mapping.
        unsafe {
            ptr::copy_nonoverlapping([0xffu8, 0x00, 0x00].as_ptr(), addr.cast::<u8>(), 3);
            munmap(addr, 3).ok();
        }
        return Some(ShmGuard(name));
    }
    None
}

#[cfg(not(unix))]
fn create_shm_probe() -> Option<()> {
    None
}

/// Create a 3-byte 1x1 RGB24 probe file in the system temp directory whose
/// name contains `tty-graphics-protocol`, as required by the Kitty spec.
fn create_temp_file_probe() -> Option<TempFileGuard> {
    let dir = env::temp_dir();
    let pid = process::id();
    for _ in 0..8 {
        let seq = PROBE_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("tty-graphics-protocol-canopy-probe-{pid}-{seq}"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        if let Ok(mut file) = opts.open(&path) {
            if file.write_all(&[0xff, 0x00, 0x00]).is_ok() {
                return Some(TempFileGuard(path));
            }
            drop(fs::remove_file(&path));
            return None;
        }
    }
    None
}

/// Assemble the startup probe sequence batch, optionally including `t=t` and
/// `t=s` local transfer queries.
fn build_probe_sequence(temp_file_path: Option<&str>, shm_name: Option<&str>) -> Vec<u8> {
    let mut seq = Vec::with_capacity(320);
    seq.extend_from_slice(b"\x1b_Gi=31337,a=q,e=T,U=1\x1b\\");
    seq.extend_from_slice(b"\x1b_Gi=31338,a=q,s=1,v=1,f=24,t=d;/wAA\x1b\\");
    if let Some(path) = temp_file_path {
        seq.extend_from_slice(b"\x1b_Gi=31339,a=q,s=1,v=1,f=24,t=t;");
        seq.extend_from_slice(BASE64.encode(path.as_bytes()).as_bytes());
        seq.extend_from_slice(b"\x1b\\");
    }
    if let Some(name) = shm_name {
        seq.extend_from_slice(b"\x1b_Gi=31340,a=q,s=1,v=1,f=24,t=s;");
        seq.extend_from_slice(BASE64.encode(name.as_bytes()).as_bytes());
        seq.extend_from_slice(b"\x1b\\");
    }
    seq
}

/// Cell width and height in device pixels.
type Pitch = (u16, u16);

/// Prefer an explicit pitch. TIOCGWINSZ may include padding, so a quotient
/// with a remainder is only an image estimate. A resize can race the ioctl.
fn cell_pixels(
    grid: (u16, u16),
    window: Option<terminal::WindowSize>,
    measured: Option<Pitch>,
) -> (Option<Pitch>, Option<Pitch>, FramePitchSource) {
    let (cols, rows) = grid;
    if cols == 0 || rows == 0 {
        return (None, None, FramePitchSource::Unavailable);
    }
    let window = window.filter(|ws| (ws.columns, ws.rows) == grid);
    let quotient = window
        .as_ref()
        .map(|ws| (ws.width / cols, ws.height / rows))
        .filter(|&(w, h)| w > 0 && h > 0);
    let measured = measured.filter(|&(w, h)| w > 0 && h > 0);
    let exact = measured.or_else(|| {
        let ws = window?;
        quotient.filter(|_| ws.width % cols == 0 && ws.height % rows == 0)
    });
    let pitch = exact.filter(|&(w, h)| {
        i32::from(cols).checked_mul(i32::from(w)).is_some()
            && i32::from(rows).checked_mul(i32::from(h)).is_some()
    });
    let source = match (pitch, measured) {
        (None, _) => FramePitchSource::Unavailable,
        (Some(_), Some(_)) => FramePitchSource::Report,
        (Some(_), None) => FramePitchSource::Window,
    };
    (measured.or(quotient), pitch, source)
}

impl ProbeResult {
    /// Choose native rules independently of color, Kitty and mouse units.
    pub(super) fn native_frames(self) -> bool {
        self.fallback().is_none()
    }

    /// Explain the negotiated choice without any application override.
    pub(super) fn fallback(self) -> Option<FrameFallback> {
        if !self.complete {
            Some(FrameFallback::IncompleteProbe)
        } else if !self.supports_rules() {
            Some(FrameFallback::MissingFeature)
        } else if !self.pitch.is_some_and(|(w, h)| w > 0 && h > 0) {
            Some(FrameFallback::UnusablePitch)
        } else {
            None
        }
    }

    /// The protocol parser verifies the prerequisites for each extension.
    /// Ordinary style support alone says nothing about patterned junctions.
    fn supports_rules(self) -> bool {
        self.features.is_some_and(|features| {
            features.junction
                && features.arm_colors
                && features.overlay_fills
                && features.overlay_gap
                && features.junction_style
        })
    }

    /// Refresh pitch and protocol together on a resize or zoom. Retire
    /// the previous values even if the dimensions have not changed.
    pub(super) fn refresh(
        &mut self,
        grid: (u16, u16),
        window: Option<terminal::WindowSize>,
        replies: &Replies,
    ) {
        self.complete = replies.da1;
        self.features = replies.borders.filter(|_| replies.da1);
        (self.capabilities.cell_pixels, self.pitch, self.pitch_source) =
            cell_pixels(grid, window, replies.cells);
    }

    /// Select only capabilities acknowledged by this batch.
    fn from_replies(
        grid: (u16, u16),
        window: Option<terminal::WindowSize>,
        replies: &Replies,
    ) -> Self {
        let mut result = Self {
            modes: MouseModes {
                sgr: replies.sgr,
                pixels: replies.pixels,
            },
            capabilities: GraphicsCapabilities {
                kitty_placeholders: replies.kitty.iter().any(|id| matches!(id, 31337..=31340)),
                cell_pixels: None,
            },
            kitty_local_temp_file: replies.kitty.contains(&31339),
            kitty_shared_memory: replies.kitty.contains(&31340),
            ..Self::default()
        };
        result.refresh(grid, window, replies);
        result
    }
}

/// Discover graphics, cell dimensions and frame support in one transaction.
/// NO_COLOR disables the Kitty transfers, whose image IDs need RGB, while
/// preserving the frame and mouse probes.
pub(super) fn probe_terminal(
    input: &mut Input,
    grid: (u16, u16),
    options: RunOptions,
) -> io::Result<ProbeResult> {
    let color = !style::Colored::ansi_color_disabled_memoized();
    let temp_guard = color.then(create_temp_file_probe).flatten();
    let temp_path = temp_guard.as_ref().and_then(|guard| guard.0.to_str());
    let shm_guard = color.then(create_shm_probe).flatten();
    #[cfg(unix)]
    let shm_name = shm_guard.as_ref().map(|guard| guard.0.as_str());
    #[cfg(not(unix))]
    let shm_name: Option<&str> = None;
    let sequence = if color {
        build_probe_sequence(temp_path, shm_name)
    } else {
        Vec::new()
    };
    let extensions = !options.force_glyphs;
    let requests = Probe {
        kitty: &sequence,
        cells: true,
        sgr: extensions,
        pixels: extensions,
        borders: extensions,
    };
    let replies = input.probe(&mut io::stderr(), requests, options.probe_timeout)?;
    Ok(ProbeResult::from_replies(
        grid,
        terminal::window_size().ok(),
        &replies,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_probe_response(raw: &[u8]) -> ProbeResult {
        let sequence = build_probe_sequence(Some("probe"), Some("shm"));
        let requests = Probe {
            kitty: &sequence,
            cells: true,
            sgr: true,
            pixels: true,
            borders: true,
        };
        ProbeResult::from_replies((80, 24), None, &requests.decode(raw))
    }

    #[test]
    fn only_exact_or_explicit_pitch_can_drive_mouse_input() {
        let window = |width| {
            Some(terminal::WindowSize {
                columns: 80,
                rows: 24,
                width,
                height: 432,
            })
        };
        assert_eq!(
            cell_pixels((80, 24), window(720), None),
            (Some((9, 18)), Some((9, 18)), FramePitchSource::Window)
        );
        assert_eq!(
            cell_pixels((80, 24), window(721), None),
            (Some((9, 18)), None, FramePitchSource::Unavailable)
        );
        assert_eq!(
            cell_pixels((80, 24), window(721), Some((10, 21))),
            (Some((10, 21)), Some((10, 21)), FramePitchSource::Report)
        );
        let unavailable = (None, None, FramePitchSource::Unavailable);
        assert_eq!(cell_pixels((81, 24), window(720), None), unavailable);
        assert_eq!(cell_pixels((0, 24), window(720), None), unavailable);
        assert_eq!(cell_pixels((65535, 24), None, Some((65535, 20))).1, None);
    }

    #[test]
    fn native_frames_require_a_complete_unambiguous_reply_before_da1() {
        let full = itty_protocol::REPLY.as_bytes();
        let base = itty_protocol::BASE_REPLY.as_bytes();
        let unsupported = b"\x1bP1+bcell-border;ok;2;rect,pen,half,center,palette\x1b\\";
        let da = b"\x1b[?6c";
        let parse = |parts: &[&[u8]]| parse_probe_response(&parts.concat()).supports_rules();
        assert!(parse(&[full, da]));
        for result in [
            parse(&[da]),
            parse(&[base, da]),
            parse(&[full]),
            parse(&[da, full]),
            parse(&[unsupported, da]),
            parse(&[full, unsupported, da]),
            parse(&[full, base, da]),
        ] {
            assert!(!result);
        }
        for feature in [
            "style",
            "round",
            "radius",
            "outside",
            "offset",
            "junction",
            "arm-colors",
            "overlay-fills",
            "overlay-gap",
            "junction-style",
        ] {
            let partial = itty_protocol::REPLY.replacen(&format!(",{feature}"), "", 1);
            assert!(!parse(&[partial.as_bytes(), da]), "missing {feature}");
        }
        // Canopy never sends ordinary stroke priorities.
        let no_priority = itty_protocol::REPLY.replace(",priority", "");
        assert!(parse(&[no_priority.as_bytes(), da]));
    }

    #[test]
    fn native_frames_require_pitch_but_not_pixel_mouse_reports_or_kitty() {
        let mut probe =
            parse_probe_response(&[itty_protocol::REPLY.as_bytes(), b"\x1b[?6c"].concat());
        assert!(!probe.native_frames());
        probe.pitch = Some((17, 0));
        assert!(!probe.native_frames());
        probe.pitch = Some((17, 37));
        assert!(probe.native_frames());
        assert_eq!(probe.modes.pixels, None);
        assert!(!probe.capabilities.kitty_placeholders);
    }

    #[test]
    fn parses_pronk_feature_query_and_da1_reply() {
        let raw = b"\x1b_Gi=31337,e=T,U=1;OK\x1b\\\x1b_Gi=31338;OK\x1b\\\x1b_Gi=31339;OK\x1b\\\x1b_Gi=31340;OK\x1b\\\x1b[6;16;8t\x1b[?6c";
        let reply = parse_probe_response(raw);
        assert_eq!(
            reply,
            ProbeResult {
                capabilities: GraphicsCapabilities {
                    kitty_placeholders: true,
                    cell_pixels: Some((8, 16))
                },
                kitty_local_temp_file: true,
                kitty_shared_memory: true,
                pitch: Some((8, 16)),
                pitch_source: FramePitchSource::Report,
                complete: true,
                ..ProbeResult::default()
            }
        );
    }

    #[test]
    fn rejected_temp_file_probe_falls_back_to_direct_uploads() {
        let raw = b"\x1b_Gi=31338;OK\x1b\\\x1b_Gi=31339;ENOENT:remote\x1b\\\x1b[?62;c";
        let reply = parse_probe_response(raw);
        assert!(reply.capabilities.kitty_placeholders);
        assert!(!reply.kitty_local_temp_file);
        assert!(reply.complete);
    }

    #[test]
    fn parses_classic_kitty_reply_without_feature_query() {
        let raw = b"\x1b_Gi=31338;OK\x1b\\\x1b[?62;c";
        let reply = parse_probe_response(raw);
        assert!(reply.capabilities.kitty_placeholders);
        assert!(reply.complete);
        assert_eq!(reply.capabilities.cell_pixels, None);
    }

    #[test]
    fn parses_non_kitty_terminal_with_da1_only() {
        let raw = b"\x1b[?64;1;2;6;22c";
        let reply = parse_probe_response(raw);
        assert!(!reply.capabilities.kitty_placeholders);
        assert!(reply.complete);
        assert_eq!(reply.capabilities.cell_pixels, None);
    }

    #[test]
    fn feature_query_without_u1_does_not_enable_placeholders() {
        let raw = b"\x1b_Gi=31337,e=T;OK\x1b\\\x1b[?6c";
        let reply = parse_probe_response(raw);
        assert!(!reply.capabilities.kitty_placeholders);
        assert!(reply.complete);
    }

    #[test]
    fn ignores_kitty_error_replies_and_zero_cell_sizes() {
        let raw = b"\x1b_Gi=31338;EINVAL:bad\x1b\\\x1b[6;0;8t\x1b[?6c";
        let reply = parse_probe_response(raw);
        assert!(!reply.capabilities.kitty_placeholders);
        assert!(reply.complete);
        assert_eq!(reply.capabilities.cell_pixels, None);
    }
}
