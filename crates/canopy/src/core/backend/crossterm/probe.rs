//! Non-blocking startup probe for Kitty graphics support and cell pixel size.
//!
//! Runs once right after raw mode and the alternate screen are acquired, before
//! crossterm starts its async input stream, so standard input belongs solely to
//! this probe. Every terminal answers the trailing Primary Device Attributes
//! (`CSI c`) query in order, so terminals without Kitty graphics return
//! immediately instead of waiting out the safety timeout.

use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::PathBuf,
    process,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use crossterm::{style, terminal};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::{Errno, read},
    stdio::stdin,
};

use crate::render::GraphicsCapabilities;

/// Image ID used for the Kitty 0.50+ feature query (`e=T,U=1`).
const FEATURE_QUERY_ID: &str = "i=31337";
/// Image ID used for the standard Kitty 1x1 transmission query (`a=q`).
const CLASSIC_QUERY_ID: &str = "i=31338";
/// Image ID used for the 1x1 local temporary-file (`t=t`) transfer probe.
const TEMP_FILE_QUERY_ID: &str = "i=31339";
/// Image ID used for the 1x1 POSIX shared-memory (`t=s`) transfer probe.
const SHM_QUERY_ID: &str = "i=31340";
/// Maximum total time spent waiting for terminal probe replies.
const PROBE_TIMEOUT: Duration = Duration::from_millis(150);
/// Maximum probe response bytes buffered before stopping.
const MAX_PROBE_BYTES: usize = 4096;
/// Monotonic suffix for temporary probe files and shm objects.
static PROBE_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Capabilities discovered by the startup terminal probe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ProbeResult {
    /// Graphics capabilities exposed to Canopy layouts and widgets.
    pub(super) capabilities: GraphicsCapabilities,
    /// True when the terminal verified local `t=t` temp-file transfers over
    /// the same filesystem.
    pub(super) kitty_local_temp_file: bool,
    /// True when the terminal verified POSIX shared-memory (`t=s`) transfers.
    pub(super) kitty_shared_memory: bool,
}

/// Parsed result of the startup capability probe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ProbeReply {
    /// Whether the terminal acknowledged Kitty graphics support.
    kitty_placeholders: bool,
    /// Whether the terminal accepted the local `t=t` temporary-file probe.
    kitty_local_temp_file: bool,
    /// Whether the terminal accepted the POSIX shared-memory (`t=s`) probe.
    kitty_shared_memory: bool,
    /// Optional cell `(width, height)` in pixels reported by `CSI 16 t`.
    cell_pixels: Option<(u16, u16)>,
    /// Whether the trailing `DA1` sentinel response has arrived.
    saw_da1: bool,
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
    seq.extend_from_slice(b"\x1b[16t\x1b[c");
    seq
}

/// Query cell pixel dimensions `(width, height)` from `TIOCGWINSZ`, returning
/// `None` when the terminal does not populate pixel dimensions.
pub(super) fn window_cell_pixels() -> Option<(u16, u16)> {
    let ws = terminal::window_size().ok()?;
    if ws.columns == 0 || ws.rows == 0 || ws.width == 0 || ws.height == 0 {
        return None;
    }
    let cell_w = ws.width / ws.columns;
    let cell_h = ws.height / ws.rows;
    (cell_w > 0 && cell_h > 0).then_some((cell_w, cell_h))
}

/// Probe the live terminal for Kitty Unicode placeholder support, local `t=t`
/// temp-file transfers, and cell pixel dimensions.
///
/// Under `NO_COLOR`, SGR foreground colors are suppressed so 24-bit RGB image
/// IDs cannot be transmitted; Kitty graphics stay disabled in that mode.
pub(super) fn probe_terminal() -> ProbeResult {
    let ioctl_pixels = window_cell_pixels();
    if style::Colored::ansi_color_disabled_memoized() {
        return ProbeResult {
            capabilities: GraphicsCapabilities {
                kitty_placeholders: false,
                cell_pixels: ioctl_pixels,
            },
            kitty_local_temp_file: false,
            kitty_shared_memory: false,
        };
    }

    let reply = run_probe().unwrap_or_default();
    ProbeResult {
        capabilities: GraphicsCapabilities {
            kitty_placeholders: reply.kitty_placeholders,
            cell_pixels: ioctl_pixels.or(reply.cell_pixels),
        },
        kitty_local_temp_file: reply.kitty_local_temp_file,
        kitty_shared_memory: reply.kitty_shared_memory,
    }
}

/// Write the probe batch to standard error and read replies from standard
/// input until `DA1` arrives or [`PROBE_TIMEOUT`] elapses.
fn run_probe() -> io::Result<ProbeReply> {
    let temp_guard = create_temp_file_probe();
    let temp_path = temp_guard.as_ref().and_then(|guard| guard.0.to_str());
    let shm_guard = create_shm_probe();
    #[cfg(unix)]
    let shm_name = shm_guard.as_ref().map(|guard| guard.0.as_str());
    #[cfg(not(unix))]
    let shm_name: Option<&str> = None;
    let sequence = build_probe_sequence(temp_path, shm_name);

    let mut err = io::stderr().lock();
    err.write_all(&sequence)?;
    err.flush()?;
    drop(err);

    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut buf = Vec::with_capacity(256);
    let mut chunk = [0u8; 256];
    let stdin_fd = stdin();

    while buf.len() < MAX_PROBE_BYTES {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        let timeout = Timespec {
            tv_sec: i64::try_from(remaining.as_secs()).unwrap_or(0),
            tv_nsec: i64::from(remaining.subsec_nanos()),
        };
        let mut fds = [PollFd::new(&stdin_fd, PollFlags::IN)];
        let ready = match poll(&mut fds, Some(&timeout)) {
            Ok(count) => count,
            Err(err) if err == Errno::INTR => continue,
            Err(_) => break,
        };
        if ready == 0 {
            break;
        }
        match read(stdin_fd, &mut chunk) {
            Ok(0) => break,
            Ok(count) => {
                buf.extend_from_slice(&chunk[..count]);
                let parsed = parse_probe_response(&buf);
                if parsed.saw_da1 {
                    return Ok(parsed);
                }
            }
            Err(err) if err == Errno::INTR => continue,
            Err(_) => break,
        }
    }

    Ok(parse_probe_response(&buf))
}

/// Parse Kitty graphics replies, `CSI 6 ; <h> ; <w> t`, and `DA1` from `raw`.
fn parse_probe_response(raw: &[u8]) -> ProbeReply {
    let mut reply = ProbeReply::default();
    let mut pos = 0;

    while pos < raw.len() {
        if raw[pos] != 0x1b || pos + 1 >= raw.len() {
            pos += 1;
            continue;
        }
        match raw[pos + 1] {
            // APC: ESC _ G <meta>;<status> ESC \
            b'_' => {
                let start = pos + 2;
                let Some(rel_end) = find_st(&raw[start..]) else {
                    break;
                };
                let body = &raw[start..start + rel_end];
                if let Some(rest) = body.strip_prefix(b"G") {
                    match kitty_reply_kind(rest) {
                        Some(KittyReplyKind::Placeholders) => {
                            reply.kitty_placeholders = true;
                        }
                        Some(KittyReplyKind::LocalTempFile) => {
                            reply.kitty_placeholders = true;
                            reply.kitty_local_temp_file = true;
                        }
                        Some(KittyReplyKind::SharedMemory) => {
                            reply.kitty_placeholders = true;
                            reply.kitty_shared_memory = true;
                        }
                        None => {}
                    }
                }
                pos = start + rel_end + 2;
            }
            // CSI: ESC [ <params> <final>
            b'[' => {
                let start = pos + 2;
                let mut end = start;
                while end < raw.len() && !(0x40..=0x7e).contains(&raw[end]) {
                    end += 1;
                }
                if end >= raw.len() {
                    break;
                }
                let params = &raw[start..end];
                match raw[end] {
                    b'c' if params.starts_with(b"?") => {
                        reply.saw_da1 = true;
                    }
                    b't' => {
                        if let Some(pixels) = parse_cell_size_reply(params) {
                            reply.cell_pixels = Some(pixels);
                        }
                    }
                    _ => {}
                }
                pos = end + 1;
            }
            _ => {
                pos += 1;
            }
        }
    }

    reply
}

/// Locate the offset of `ST` (`ESC \`) inside `slice`.
fn find_st(slice: &[u8]) -> Option<usize> {
    slice.windows(2).position(|pair| pair == b"\x1b\\")
}

/// Which probe query an `OK` Kitty reply acknowledged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KittyReplyKind {
    /// Standard placeholder or direct-transmit probe (`i=31337` or `i=31338`).
    Placeholders,
    /// Local temporary-file transfer probe (`i=31339`).
    LocalTempFile,
    /// POSIX shared-memory transfer probe (`i=31340`).
    SharedMemory,
}

/// Classify a Kitty graphics APC payload acknowledging one of our probe IDs
/// with `OK`.
fn kitty_reply_kind(body: &[u8]) -> Option<KittyReplyKind> {
    let text = str::from_utf8(body).ok()?;
    let (meta, status) = text.split_once(';')?;
    if status != "OK" {
        return None;
    }
    if meta.split(',').any(|part| part == SHM_QUERY_ID) {
        return Some(KittyReplyKind::SharedMemory);
    }
    if meta.split(',').any(|part| part == TEMP_FILE_QUERY_ID) {
        return Some(KittyReplyKind::LocalTempFile);
    }
    if meta.split(',').any(|part| part == FEATURE_QUERY_ID) {
        return meta
            .split(',')
            .any(|part| part == "U=1")
            .then_some(KittyReplyKind::Placeholders);
    }
    if meta.split(',').any(|part| part == CLASSIC_QUERY_ID) {
        return Some(KittyReplyKind::Placeholders);
    }
    None
}

/// Parse `6;<height>;<width>` from a `CSI 16 t` reply into `(width, height)`.
fn parse_cell_size_reply(params: &[u8]) -> Option<(u16, u16)> {
    let text = str::from_utf8(params).ok()?;
    let mut parts = text.split(';');
    if parts.next()? != "6" {
        return None;
    }
    let height: u16 = parts.next()?.parse().ok()?;
    let width: u16 = parts.next()?.parse().ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pronk_feature_query_and_da1_reply() {
        let raw = b"\x1b_Gi=31337,e=T,U=1;OK\x1b\\\x1b_Gi=31338;OK\x1b\\\x1b_Gi=31339;OK\x1b\\\x1b_Gi=31340;OK\x1b\\\x1b[6;16;8t\x1b[?6c";
        let reply = parse_probe_response(raw);
        assert_eq!(
            reply,
            ProbeReply {
                kitty_placeholders: true,
                kitty_local_temp_file: true,
                kitty_shared_memory: true,
                cell_pixels: Some((8, 16)),
                saw_da1: true,
            }
        );
    }

    #[test]
    fn rejected_temp_file_probe_falls_back_to_direct_uploads() {
        let raw = b"\x1b_Gi=31338;OK\x1b\\\x1b_Gi=31339;ENOENT:remote\x1b\\\x1b[?62;c";
        let reply = parse_probe_response(raw);
        assert!(reply.kitty_placeholders);
        assert!(!reply.kitty_local_temp_file);
        assert!(reply.saw_da1);
    }

    #[test]
    fn parses_classic_kitty_reply_without_feature_query() {
        let raw = b"\x1b_Gi=31338;OK\x1b\\\x1b[?62;c";
        let reply = parse_probe_response(raw);
        assert!(reply.kitty_placeholders);
        assert!(reply.saw_da1);
        assert_eq!(reply.cell_pixels, None);
    }

    #[test]
    fn parses_non_kitty_terminal_with_da1_only() {
        let raw = b"\x1b[?64;1;2;6;22c";
        let reply = parse_probe_response(raw);
        assert!(!reply.kitty_placeholders);
        assert!(reply.saw_da1);
        assert_eq!(reply.cell_pixels, None);
    }

    #[test]
    fn feature_query_without_u1_does_not_enable_placeholders() {
        let raw = b"\x1b_Gi=31337,e=T;OK\x1b\\\x1b[?6c";
        let reply = parse_probe_response(raw);
        assert!(!reply.kitty_placeholders);
        assert!(reply.saw_da1);
    }

    #[test]
    fn ignores_kitty_error_replies_and_zero_cell_sizes() {
        let raw = b"\x1b_Gi=31338;EINVAL:bad\x1b\\\x1b[6;0;8t\x1b[?6c";
        let reply = parse_probe_response(raw);
        assert!(!reply.kitty_placeholders);
        assert!(reply.saw_da1);
        assert_eq!(reply.cell_pixels, None);
    }
}
