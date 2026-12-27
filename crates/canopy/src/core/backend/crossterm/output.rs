//! Terminal output: frame encoding and emission.

use std::{
    collections::{HashMap, HashSet},
    env,
    fs::{self, OpenOptions},
    io::{self, Stderr, Write},
    iter,
    path::PathBuf,
    process,
    sync::atomic::{AtomicU64, Ordering},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use flate2::{Compression, write::ZlibEncoder};
use itty_protocol::{Change, Features};
use xterm::{QueueableCommand as _, clipboard::CopyToClipboard, style, terminal::BorderCommand};

use super::translate_result;
#[cfg(any(test, feature = "testing"))]
use crate::testing::backend::FrameCapture;
use crate::{
    core::text,
    error::Result,
    geom::Point,
    render::{GraphicPlacement, PLACEHOLDER_CHAR, RenderBackend},
    style::{Color, ResolvedStyle},
};

/// Maximum base64 bytes emitted per Kitty graphics APC chunk.
const KITTY_CHUNK_BYTES: usize = 4096;
/// Minimum raw RGBA8 byte length that uses local `t=t` temp-file transfers
/// instead of inline zlib-compressed `t=d` chunks.
const KITTY_TEMP_FILE_THRESHOLD: usize = 16 * 1024;
/// Monotonic counter for unique Kitty temporary-file upload paths.
static KITTY_TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);
/// Begin Synchronized Output (DEC private mode 2026).
const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";
/// End Synchronized Output (DEC private mode 2026).
const SYNC_END: &[u8] = b"\x1b[?2026l";
/// Maximum frame payload assembled on the stack for a single synchronized
/// write.
const SYNC_STACK_LIMIT: usize = 4096;

/// Metadata of a Kitty image currently held in the remote terminal's memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UploadedGraphic {
    /// Pixel buffer revision last uploaded for this image ID.
    revision: u64,
    /// Uploaded image width in pixels.
    width: u32,
    /// Uploaded image height in pixels.
    height: u32,
    /// Virtual placement width in terminal columns (`c`).
    cols: u32,
    /// Virtual placement height in terminal rows (`r`).
    rows: u32,
    /// Source crop X origin in pixels.
    src_x: u32,
    /// Source crop Y origin in pixels.
    src_y: u32,
    /// Source crop width in pixels.
    src_width: u32,
    /// Source crop height in pixels.
    src_height: u32,
}

/// Append the decimal digits of `value`.
fn push_decimal(out: &mut Vec<u8>, value: u16) {
    let mut digits = [0; 5];
    let mut at = digits.len();
    let mut value = value;
    loop {
        at -= 1;
        digits[at] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    out.extend_from_slice(&digits[at..]);
}

/// Append the SGR parameters of a color after its `38;` or `48;`, as
/// xterm writes them: the named colors as palette indices.
fn push_color(out: &mut Vec<u8>, color: Color) {
    let index = match color {
        Color::Rgb { r, g, b } => {
            out.extend_from_slice(b"2");
            for channel in [r, g, b] {
                out.push(b';');
                push_decimal(out, channel.into());
            }
            return;
        }
        Color::AnsiValue(value) => value,
        Color::Black => 0,
        Color::DarkRed => 1,
        Color::DarkGreen => 2,
        Color::DarkYellow => 3,
        Color::DarkBlue => 4,
        Color::DarkMagenta => 5,
        Color::DarkCyan => 6,
        Color::Grey => 7,
        Color::DarkGrey => 8,
        Color::Red => 9,
        Color::Green => 10,
        Color::Yellow => 11,
        Color::Blue => 12,
        Color::Magenta => 13,
        Color::Cyan => 14,
        Color::White => 15,
    };
    out.extend_from_slice(b"5;");
    push_decimal(out, index.into());
}

/// Append a cursor move to `(x, y)`.
fn push_move(out: &mut Vec<u8>, x: u16, y: u16) {
    out.extend_from_slice(b"\x1b[");
    push_decimal(out, y.saturating_add(1));
    out.push(b';');
    push_decimal(out, x.saturating_add(1));
    out.push(b'H');
}

/// Convert a terminal cell coordinate into the xterm `u16` range.
fn cell_coord(value: u32) -> io::Result<u16> {
    u16::try_from(value).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "terminal coordinate exceeds u16",
        )
    })
}

/// Kitty pixel upload medium negotiated at startup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum KittyTransport {
    /// Inline zlib-compressed base64 chunks (`t=d,o=z`).
    #[default]
    Direct,
    /// Uncompressed local temporary file (`t=t`).
    LocalTempFile,
    /// Uncompressed POSIX shared-memory object (`t=s`), with `t=t` fallback.
    SharedMemory,
}

/// Pending local resource written for an unflushed Kitty upload frame.
enum PendingUpload {
    /// Temporary file path to delete if the frame never flushes.
    TempFile(PathBuf),
    /// POSIX shared-memory name to unlink if the frame never flushes.
    #[cfg(unix)]
    Shm(String),
}

/// The test sink captures the same bytes that would go to stderr.
enum Output {
    /// Write a complete frame under one lock.
    Terminal(Stderr),
    /// Retain writes for an independent receiver.
    #[cfg(any(test, feature = "testing"))]
    Capture(FrameCapture),
}

/// xterm-backed render backend.
pub struct CrosstermRender {
    /// Color policy for both SGR and border commands in this session.
    color: bool,
    /// Capabilities explicitly acknowledged by this terminal.
    pub(super) borders: Option<Features>,
    /// Destination for synchronized frames and recovery writes.
    fp: Output,
    /// Encoded commands for the current frame, discarded if emission fails.
    pending: Vec<u8>,
    /// Where the encoded commands leave the cursor, when that is known.
    cursor: Option<(u16, u16)>,
    /// The style the encoded commands set last this frame.
    style: Option<ResolvedStyle>,
    /// Kitty images currently uploaded to the terminal, keyed by image ID.
    uploaded: HashMap<u32, UploadedGraphic>,
    /// Preferred Kitty upload medium verified by the startup probe.
    kitty_transport: KittyTransport,
    /// Local upload resources referenced by `self.pending` that have not yet
    /// been flushed to the terminal.
    pending_uploads: Vec<PendingUpload>,
}

impl Drop for CrosstermRender {
    fn drop(&mut self) {
        self.cleanup_pending_uploads();
    }
}

impl CrosstermRender {
    /// Capture full-color frames with all border features and inline uploads.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn capturing() -> Self {
        let mut renderer = Self::default();
        renderer.color = true;
        renderer.borders = Some(Features::ALL);
        renderer.fp = Output::Capture(FrameCapture::default());
        renderer
    }

    /// Inspect writes or arrange a short write on the test sink.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn capture(&mut self) -> &mut FrameCapture {
        match &mut self.fp {
            Output::Capture(capture) => capture,
            Output::Terminal(_) => unreachable!("only a capturing renderer records output"),
        }
    }

    /// Build a renderer with explicit Kitty upload transport policy.
    pub(super) fn with_kitty_transport(kitty_transport: KittyTransport) -> Self {
        let mut renderer = Self::default();
        renderer.kitty_transport = kitty_transport;
        renderer
    }

    /// Delete any temporary Kitty transfer resources that were queued into an
    /// unflushed or failed frame.
    fn cleanup_pending_uploads(&mut self) {
        for upload in self.pending_uploads.drain(..) {
            match upload {
                PendingUpload::TempFile(path) => drop(fs::remove_file(path)),
                #[cfg(unix)]
                PendingUpload::Shm(name) => {
                    use rustix::shm;
                    shm::unlink(&name).ok();
                }
            }
        }
    }
    /// Write APC strings, `ESC _ payload ESC \`, after the emitted frame.
    pub(super) fn write_apcs(&mut self, payloads: &[String]) -> io::Result<()> {
        for payload in payloads {
            encode_apc(&mut self.pending, payload);
        }
        self.flush()
    }

    /// Write `text` to the terminal's clipboard with OSC 52. The terminal gives
    /// no answer.
    pub(super) fn write_copy(&mut self, text: &str) -> io::Result<()> {
        encode_copy(&mut self.pending, text)?;
        self.flush()
    }

    /// Delete all uploaded Kitty graphics from the terminal before exit.
    ///
    /// Emits explicit ID deletions first because Kitty `U=1` virtual
    /// placements require ID-targeted deletion in addition to `d=A`.
    pub(super) fn clear_graphics(&mut self) -> io::Result<()> {
        if self.uploaded.is_empty() {
            return Ok(());
        }
        let mut ids: Vec<u32> = self.uploaded.keys().copied().collect();
        ids.sort_unstable();
        self.uploaded.clear();
        for id in ids {
            write!(self.pending, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\")?;
        }
        self.pending.extend_from_slice(b"\x1b_Ga=d,d=A,q=2\x1b\\");
        self.flush()
    }

    /// Flush pending output. On failure, drop tracked upload state so the next
    /// frame re-transmits cleanly.
    fn flush(&mut self) -> io::Result<()> {
        let result = match &mut self.fp {
            Output::Terminal(handle) => flush_frame(&mut handle.lock(), &mut self.pending),
            #[cfg(any(test, feature = "testing"))]
            Output::Capture(capture) => flush_frame(capture, &mut self.pending),
        };
        self.finish_flush(result)
    }

    /// Flush a visual frame wrapped in Mode 2026 Synchronized Output so Kitty
    /// graphics commands and cell updates apply atomically.
    fn flush_synchronized(&mut self) -> io::Result<()> {
        let result = match &mut self.fp {
            Output::Terminal(handle) => {
                flush_synchronized_frame(&mut handle.lock(), &mut self.pending)
            }
            #[cfg(any(test, feature = "testing"))]
            Output::Capture(capture) => flush_synchronized_frame(capture, &mut self.pending),
        };
        self.finish_flush(result)
    }

    /// Drop tracked upload state on failure so the next frame re-transmits.
    fn finish_flush(&mut self, result: io::Result<()>) -> io::Result<()> {
        if result.is_err() {
            self.uploaded.clear();
            self.cleanup_pending_uploads();
        } else {
            self.pending_uploads.clear();
        }
        result
    }

    /// Synchronize Kitty image uploads, virtual placements (`U=1`), and
    /// deletions for `graphics` into `self.pending`.
    ///
    /// Stale IDs are deleted before new uploads within the Mode-2026
    /// synchronized frame so terminal image stores free evicted slots before
    /// allocating replacement frames.
    fn encode_graphics_sync(&mut self, graphics: &[GraphicPlacement]) -> io::Result<()> {
        if graphics.is_empty() && self.uploaded.is_empty() {
            return Ok(());
        }
        let active_ids: HashSet<u32> = graphics.iter().map(|p| p.id.get()).collect();
        let mut stale: Vec<u32> = self
            .uploaded
            .keys()
            .copied()
            .filter(|id| !active_ids.contains(id))
            .collect();
        stale.sort_unstable();
        for id in stale {
            self.uploaded.remove(&id);
            write!(self.pending, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\")?;
        }

        for placement in graphics {
            let id = placement.id.get();
            let existing = self.uploaded.get(&id).copied();
            let needs_upload = existing.is_none_or(|prev| {
                prev.revision != placement.revision
                    || prev.width != placement.width
                    || prev.height != placement.height
            });
            if needs_upload {
                let pending = encode_kitty_transmit(
                    &mut self.pending,
                    id,
                    placement.width,
                    placement.height,
                    &placement.rgba,
                    self.kitty_transport,
                )?;
                if let Some(upload) = pending {
                    self.pending_uploads.push(upload);
                }
            }
            let target = UploadedGraphic {
                revision: placement.revision,
                width: placement.width,
                height: placement.height,
                cols: placement.cols,
                rows: placement.rows,
                src_x: placement.src_x,
                src_y: placement.src_y,
                src_width: placement.src_width,
                src_height: placement.src_height,
            };
            if needs_upload || existing != Some(target) {
                encode_kitty_virtual_placement(&mut self.pending, id, target)?;
                self.uploaded.insert(id, target);
            }
        }
        Ok(())
    }

    /// Apply a style to subsequent output, in one SGR sequence that sets
    /// what differs from the style this frame set last. A change of
    /// attributes resets them all, and then both colors.
    fn apply_style(&mut self, s: &ResolvedStyle) {
        let last = self.style.replace(*s);
        if last == Some(*s) {
            return;
        }
        let kept = last.filter(|last| last.attrs == s.attrs);
        let out = &mut self.pending;
        out.push(0x1b);
        // Each parameter follows a `;`, and the first becomes the `[`.
        let start = out.len();
        if kept.is_none() {
            out.extend_from_slice(b";0");
            let attrs = s.attrs;
            for (on, code) in [
                (attrs.bold, b";1".as_slice()),
                (attrs.crossedout, b";9"),
                (attrs.dim, b";2"),
                (attrs.italic, b";3"),
                (attrs.overline, b";53"),
                (attrs.underline, b";4"),
            ] {
                if on {
                    out.extend_from_slice(code);
                }
            }
        }
        if self.color {
            if kept.is_none_or(|kept| kept.fg != s.fg) {
                out.extend_from_slice(b";38;");
                push_color(out, s.fg);
            }
            if kept.is_none_or(|kept| kept.bg != s.bg) {
                out.extend_from_slice(b";48;");
                push_color(out, s.bg);
            }
        }
        if out.len() == start {
            out.pop();
            return;
        }
        out[start] = b'[';
        out.push(b'm');
    }

    /// Write text at a position.
    fn text(&mut self, loc: Point, txt: &str) -> io::Result<()> {
        for run in positioned_text_runs(loc, txt) {
            let x = cell_coord(run.location.x)?;
            let y = cell_coord(run.location.y)?;
            if self.cursor != Some((x, y)) {
                push_move(&mut self.pending, x, y);
            }
            self.pending.extend_from_slice(run.text.as_bytes());
            // Every terminal agrees on the width of printable ASCII, so the
            // cursor's place after it is known.
            self.cursor = text::printable_ascii(run.text)
                .then(|| u16::try_from(run.text.len()).ok())
                .flatten()
                .and_then(|columns| x.checked_add(columns))
                .map(|end| (end, y));
        }
        Ok(())
    }
}

/// Append the APC string `ESC _ payload ESC \` to `out`.
fn encode_apc(out: &mut Vec<u8>, payload: &str) {
    out.extend_from_slice(b"\x1b_");
    out.extend_from_slice(payload.as_bytes());
    out.extend_from_slice(b"\x1b\\");
}

/// Write raw RGBA8 bytes to a private temporary file named with the Kitty
/// `tty-graphics-protocol` marker so the terminal reads and unlinks it.
fn try_write_kitty_temp_file(rgba: &[u8]) -> Option<PathBuf> {
    let dir = env::temp_dir();
    let pid = process::id();
    for _ in 0..8 {
        let seq = KITTY_TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("tty-graphics-protocol-canopy-{pid}-{seq}"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        if let Ok(mut file) = opts.open(&path) {
            if file.write_all(rgba).is_ok() {
                return Some(path);
            }
            drop(fs::remove_file(&path));
            return None;
        }
    }
    None
}

/// Write raw RGBA8 bytes into a newly created POSIX shared-memory object so
/// local terminals supporting `t=s` read and unlink it without filesystem I/O.
#[cfg(unix)]
fn try_write_kitty_shm(rgba: &[u8]) -> Option<String> {
    use core::ptr;

    use rustix::{
        fs::ftruncate,
        mm::{MapFlags, ProtFlags, mmap, munmap},
        shm::{self, Mode, OFlags},
    };

    if rgba.is_empty() {
        return None;
    }
    let len = u64::try_from(rgba.len()).ok()?;
    let pid = process::id();
    for _ in 0..8 {
        let seq = KITTY_TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        // Keep the name <= 30 bytes to stay under macOS's 31-byte PSHMNAMLEN.
        let name = format!("/cg-{pid}-{seq}");
        let Ok(fd) = shm::open(
            &name,
            OFlags::CREATE | OFlags::EXCL | OFlags::RDWR,
            Mode::RUSR | Mode::WUSR,
        ) else {
            continue;
        };
        if ftruncate(&fd, len).is_err() {
            shm::unlink(&name).ok();
            return None;
        }
        // SAFETY: `fd` is a newly created shared-memory object sized to
        // `rgba.len()`; we map it writable, copy `rgba`, and unmap immediately.
        let mapped = unsafe {
            mmap(
                ptr::null_mut(),
                rgba.len(),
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
        // SAFETY: `addr` points to a valid `rgba.len()`-byte writable mapping.
        unsafe {
            ptr::copy_nonoverlapping(rgba.as_ptr(), addr.cast::<u8>(), rgba.len());
            munmap(addr, rgba.len()).ok();
        }
        return Some(name);
    }
    None
}

/// Emit a Kitty `a=t` upload for `rgba`: uses zero-compression POSIX shared
/// memory (`t=s`) or local temp file (`t=t`) for large payloads when
/// supported, falling back cleanly to chunked zlib-compressed direct (`t=d`).
fn encode_kitty_transmit(
    out: &mut Vec<u8>,
    id: u32,
    width: u32,
    height: u32,
    rgba: &[u8],
    transport: KittyTransport,
) -> io::Result<Option<PendingUpload>> {
    #[cfg(unix)]
    if transport == KittyTransport::SharedMemory
        && rgba.len() >= KITTY_TEMP_FILE_THRESHOLD
        && let Some(name) = try_write_kitty_shm(rgba)
    {
        let encoded_name = BASE64.encode(name.as_bytes());
        write!(
            out,
            "\x1b_Ga=t,f=32,t=s,s={width},v={height},i={id},q=2;{encoded_name}\x1b\\"
        )?;
        return Ok(Some(PendingUpload::Shm(name)));
    }
    if matches!(
        transport,
        KittyTransport::LocalTempFile | KittyTransport::SharedMemory
    ) && rgba.len() >= KITTY_TEMP_FILE_THRESHOLD
        && let Some(path) = try_write_kitty_temp_file(rgba)
    {
        if let Some(path_str) = path.to_str() {
            let encoded_path = BASE64.encode(path_str.as_bytes());
            write!(
                out,
                "\x1b_Ga=t,f=32,t=t,s={width},v={height},i={id},q=2;{encoded_path}\x1b\\"
            )?;
            return Ok(Some(PendingUpload::TempFile(path)));
        }
        drop(fs::remove_file(&path));
    }

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(rgba)?;
    let compressed = encoder.finish()?;
    let encoded = BASE64.encode(&compressed);
    let bytes = encoded.as_bytes();
    if bytes.is_empty() {
        return Ok(None);
    }
    for (index, chunk) in bytes.chunks(KITTY_CHUNK_BYTES).enumerate() {
        let more = usize::from((index + 1) * KITTY_CHUNK_BYTES < bytes.len());
        if index == 0 {
            write!(
                out,
                "\x1b_Ga=t,f=32,o=z,s={width},v={height},i={id},q=2,m={more};"
            )?;
        } else {
            write!(out, "\x1b_Gm={more};")?;
        }
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\x1b\\");
    }
    Ok(None)
}

/// Emit a Kitty `a=p,U=1` virtual placement sequence for `id`.
fn encode_kitty_virtual_placement(
    out: &mut Vec<u8>,
    id: u32,
    spec: UploadedGraphic,
) -> io::Result<()> {
    write!(out, "\x1b_Ga=p,U=1,i={id},c={},r={}", spec.cols, spec.rows)?;
    if spec.src_x != 0 {
        write!(out, ",x={}", spec.src_x)?;
    }
    if spec.src_y != 0 {
        write!(out, ",y={}", spec.src_y)?;
    }
    if spec.src_width != 0 {
        write!(out, ",w={}", spec.src_width)?;
    }
    if spec.src_height != 0 {
        write!(out, ",h={}", spec.src_height)?;
    }
    out.extend_from_slice(b",q=2\x1b\\");
    Ok(())
}

/// Append the OSC 52 string that puts `text` on the clipboard to `out`.
fn encode_copy(out: &mut Vec<u8>, text: &str) -> io::Result<()> {
    out.queue(CopyToClipboard::to_clipboard_from(text))?;
    Ok(())
}

/// Write one frame and discard its bytes even on a partial write or flush
/// error. The caller can then encode a full repaint for the next attempt.
fn flush_frame(writer: &mut impl Write, pending: &mut Vec<u8>) -> io::Result<()> {
    let result = writer.write_all(pending);
    pending.clear();
    result?;
    writer.flush()
}

/// Write one non-empty visual frame wrapped in Mode 2026 Synchronized Output,
/// discarding `pending` even on a write or flush failure. Small frames assemble
/// on the stack so they land in one write call without heap allocation.
fn flush_synchronized_frame(writer: &mut impl Write, pending: &mut Vec<u8>) -> io::Result<()> {
    if pending.is_empty() {
        return Ok(());
    }
    let result = if pending.len() <= SYNC_STACK_LIMIT {
        let mut framed = [0u8; SYNC_BEGIN.len() + SYNC_STACK_LIMIT + SYNC_END.len()];
        let payload_end = SYNC_BEGIN.len() + pending.len();
        let total = payload_end + SYNC_END.len();
        framed[..SYNC_BEGIN.len()].copy_from_slice(SYNC_BEGIN);
        framed[SYNC_BEGIN.len()..payload_end].copy_from_slice(pending);
        framed[payload_end..total].copy_from_slice(SYNC_END);
        writer.write_all(&framed[..total])
    } else {
        writer
            .write_all(SYNC_BEGIN)
            .and_then(|()| writer.write_all(pending))
            .and_then(|()| writer.write_all(SYNC_END))
    };
    pending.clear();
    result?;
    writer.flush()
}

/// A string fragment with an absolute terminal-cell location.
#[derive(Debug, PartialEq, Eq)]
struct PositionedTextRun<'a> {
    /// Location where the text run should be printed.
    location: Point,
    /// Text to print at the location.
    text: &'a str,
}

/// Return the terminal column width of one grapheme cluster, treating Kitty
/// Unicode placeholders (`U+10EEEE`) as single-column cells regardless of
/// combining diacritics.
fn run_grapheme_width(grapheme: &str) -> usize {
    if grapheme.starts_with(PLACEHOLDER_CHAR) {
        1
    } else {
        text::grapheme_width(grapheme)
    }
}

/// Borrow absolute-positioned runs, isolating wide graphemes and omitting
/// zero-width graphemes without allocating intermediate strings.
fn positioned_text_runs(loc: Point, txt: &str) -> impl Iterator<Item = PositionedTextRun<'_>> {
    let mut graphemes = text::grapheme_indices(txt).peekable();
    let mut x = loc.x;

    iter::from_fn(move || {
        loop {
            let (start, grapheme) = graphemes.next()?;
            let width = run_grapheme_width(grapheme);
            if width == 0 {
                continue;
            }

            let location = Point { x, y: loc.y };
            let mut end = start + grapheme.len();
            x = x.saturating_add(width as u32);
            if width == 1 {
                while let Some((offset, following)) =
                    graphemes.next_if(|(_, next)| run_grapheme_width(next) == 1)
                {
                    end = offset + following.len();
                    x = x.saturating_add(1);
                }
            }
            return Some(PositionedTextRun {
                location,
                text: &txt[start..end],
            });
        }
    })
}

impl Default for CrosstermRender {
    fn default() -> Self {
        Self {
            fp: Output::Terminal(io::stderr()),
            color: !style::Colored::ansi_color_disabled_memoized(),
            borders: None,
            pending: Vec::with_capacity(64 * 1024),
            cursor: None,
            style: None,
            uploaded: HashMap::new(),
            kitty_transport: KittyTransport::Direct,
            pending_uploads: Vec::new(),
        }
    }
}

/// Degrade to the peer's advertised features without changing text SGR.
fn supported_change(features: Features, color: bool, mut change: Change) -> Option<Change> {
    match &mut change {
        Change::Junction(node) => {
            if !features.junction {
                return None;
            }
            node.overlay_fills &= features.overlay_fills;
            if !node.overlay_fills || !features.overlay_gap || !color {
                node.gap = None;
            }
            if !features.arm_colors || !color {
                node.arm_colors = [None; 4];
            }
            if !color {
                node.color = itty_protocol::Color::Foreground;
                for fill in node.fills.iter_mut().flatten() {
                    *fill = itty_protocol::Outside::Default;
                }
            }
        }
        Change::Segments {
            stroke: Some(ink), ..
        } => {
            if !features.offset {
                ink.offset = 0;
            }
            if !features.style {
                ink.style = itty_protocol::Style::Solid;
            }
            if !features.priority {
                ink.priority = 0;
            }
            if !color {
                ink.color = itty_protocol::Color::Foreground;
            }
        }
        Change::Segments { stroke: None, .. } => {}
        Change::Joints {
            round,
            radius,
            outside,
            ..
        } => {
            if !features.round {
                return None;
            }
            if !features.radius {
                *radius = None;
            }
            if !color && outside.is_some() {
                *outside = Some(itty_protocol::Outside::Default);
            }
            if !features.outside {
                if outside.is_some() {
                    *round = false;
                    *radius = None;
                }
                *outside = None;
            }
        }
    }
    Some(change)
}

impl RenderBackend for CrosstermRender {
    fn begin_repaint(&mut self) -> Result<()> {
        self.pending.extend_from_slice(b"\x1b[0m");
        self.style = None;
        Ok(())
    }

    fn border(&mut self, loc: Point, change: Change, rows: u16, cols: u16) -> Result<()> {
        let Some(features) = self.borders else {
            return Ok(());
        };
        let Some(change) = supported_change(features, self.color, change) else {
            return Ok(());
        };
        let x = translate_result(cell_coord(loc.x))?;
        let y = translate_result(cell_coord(loc.y))?;
        // A previous text run may have left wrap pending, even if the
        // cached logical position equals this one. CUP clears it.
        push_move(&mut self.pending, x, y);
        self.cursor = Some((x, y));
        translate_result(BorderCommand::Rect { change, rows, cols }.write(&mut self.pending))
    }

    fn recover(&mut self) -> Result<()> {
        self.reset()?;
        self.uploaded.clear();
        // Cancel a partial CSI, DCS or APC before ending synchronization.
        // Restore the full scroll region and reset rendition and pen.
        self.pending.push(0x18);
        self.pending.extend_from_slice(SYNC_END);
        self.pending.extend_from_slice(b"\x1b[r\x1b[0m");
        translate_result(self.flush())
    }

    fn reset(&mut self) -> Result<()> {
        self.pending.clear();
        self.cleanup_pending_uploads();
        self.cursor = None;
        self.style = None;
        Ok(())
    }

    fn sync_graphics(&mut self, graphics: &[GraphicPlacement]) -> Result<()> {
        translate_result(self.encode_graphics_sync(graphics))
    }

    fn flush(&mut self) -> Result<()> {
        translate_result(self.flush_synchronized())
    }

    fn style(&mut self, s: &ResolvedStyle) -> Result<()> {
        self.apply_style(s);
        Ok(())
    }

    fn text(&mut self, loc: Point, txt: &str) -> Result<()> {
        translate_result(self.text(loc, txt))
    }

    fn park_cursor(&mut self, location: Option<Point>) -> Result<()> {
        let Some(location) = location else {
            return Ok(());
        };
        self.cursor = None;
        let x = translate_result(cell_coord(location.x))?;
        let y = translate_result(cell_coord(location.y))?;
        push_move(&mut self.pending, x, y);
        Ok(())
    }

    fn supports_char_shift(&self) -> bool {
        true
    }

    fn supports_line_shift(&self) -> bool {
        true
    }

    fn shift_chars(&mut self, loc: Point, count: i32) -> Result<()> {
        if count == 0 {
            return Ok(());
        }

        self.cursor = None;
        let count_abs = count.unsigned_abs().min(u16::MAX as u32) as u16;
        let x = translate_result(cell_coord(loc.x))?;
        let y = translate_result(cell_coord(loc.y))?;
        push_move(&mut self.pending, x, y);
        let op = if count > 0 { '@' } else { 'P' };
        translate_result(write!(self.pending, "\x1b[{count_abs}{op}"))
    }

    fn shift_lines(&mut self, top: u32, bottom: u32, count: i32) -> Result<()> {
        if count == 0 {
            return Ok(());
        }
        let top = top.min(u16::MAX as u32) as u16;
        let bottom = bottom.min(u16::MAX as u32) as u16;
        if top > bottom {
            return Ok(());
        }
        // Resetting the scroll region moves the cursor.
        self.cursor = None;
        let count_abs = count.unsigned_abs().min(u16::MAX as u32) as u16;
        translate_result(write!(self.pending, "\x1b[{};{}r", top + 1, bottom + 1))?;
        push_move(&mut self.pending, 0, top);
        let op = if count > 0 { 'T' } else { 'S' };
        translate_result(write!(self.pending, "\x1b[{count_abs}{op}\x1b[r"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn border_writes_are_gated_and_reposition_following_text() -> Result<()> {
        let mut backend = CrosstermRender::default();
        let ink = itty_protocol::Stroke {
            width: 24,
            color: itty_protocol::Color::Foreground,
            placement: itty_protocol::Placement::Centered,
            layer: itty_protocol::Layer::Below,
            style: itty_protocol::Style::Dashed,
            priority: 8,
            offset: 0,
        };
        let change = Change::Segments {
            mask: 3,
            stroke: Some(ink),
        };
        let start = Point { x: 2, y: 1 };
        backend.border(start, change, 1, 6)?;
        assert!(backend.pending.is_empty());
        backend.borders = Some(Features::default());
        backend.begin_repaint()?;
        backend.border(start, change, 1, 6)?;
        RenderBackend::text(&mut backend, start, "ok")?;
        assert_eq!(
            backend.pending,
            b"\x1b[0m\x1b[2;3H\x1bP1+bcell-border;set;3;24;fg;1;0;1;6\x1b\\ok"
        );
        Ok(())
    }

    #[test]
    fn extended_border_commands_require_negotiation_and_keep_cursor_state() -> Result<()> {
        use itty_protocol::{Color, Junction, Layer, Outside, Placement, Stroke, Style};

        let displaced = Change::Segments {
            mask: 3,
            stroke: Some(Stroke {
                width: 30,
                color: Color::Foreground,
                placement: Placement::Inside,
                layer: Layer::Below,
                style: Style::Solid,
                priority: 0,
                offset: 197,
            }),
        };
        let east = Some(Outside::Rgb(32, 42, 52));
        let joined = Change::Junction(Junction {
            arms: 3072,
            overlay_fills: false,
            gap: None,
            arm_colors: [None, None, Some(Color::Palette(9)), None],
            x: 128,
            y: 128,
            width: 30,
            color: Color::Palette(3),
            layer: Layer::Below,
            radius: 0,
            fills: [None, east, east, None],
        });
        let old = Features {
            arm_colors: false,
            ..Features::ALL
        };
        let Some(Change::Junction(uniform)) = supported_change(old, true, joined) else {
            panic!("a B peer still supports uniform junctions")
        };
        assert_eq!(uniform.arm_colors, [None; 4]);
        assert_eq!(uniform.color, Color::Palette(3));
        assert_eq!(supported_change(Features::ALL, true, joined), Some(joined));
        let mut backend = CrosstermRender::capturing();
        backend.borders = Some(Features::BASE);
        backend.border(Point::ZERO, displaced, 1, 3)?;
        backend.border(Point::new(3, 0), joined, 4, 1)?;
        assert_eq!(
            backend.pending,
            b"\x1b[1;1H\x1bP1+bcell-border;set;3;30;fg;0;0;1;3\x1b\\"
        );

        backend.pending.clear();
        backend.borders = Some(Features::ALL);
        backend.border(Point::ZERO, displaced, 1, 3)?;
        backend.color = false;
        backend.border(Point::new(3, 0), joined, 4, 1)?;
        RenderBackend::text(&mut backend, Point::new(4, 0), "ok")?;
        assert_eq!(
            backend.pending,
            concat!(
                "\x1b[1;1H\x1bP1+bcell-border;set;3;30;fg;0;0;1;3;offset=197\x1b\\",
                "\x1b[1;4H\x1bP1+bcell-border;junction;3072;128;128;30;fg;0;0;cell;default;default;cell;4;1\x1b\\",
                "\x1b[1;5Hok"
            ).as_bytes()
        );
        Ok(())
    }

    #[test]
    fn overlay_fills_require_their_own_capability() -> Result<()> {
        use itty_protocol::{Color, Junction, Layer, Outside};

        let panel = Some(Outside::Rgb(24, 36, 48));
        let edge = Change::Junction(Junction {
            arms: 768,
            x: 110,
            y: 196,
            width: 32,
            color: Color::Foreground,
            layer: Layer::Above,
            radius: 0,
            arm_colors: [None; 4],
            fills: [None, None, panel, panel],
            overlay_fills: true,
            gap: Some(Outside::Palette(3)),
        });
        for arm_colors in [false, true] {
            for (overlay_fills, overlay_gap, suffix) in [
                (false, false, ""),
                (false, true, ""),
                (true, false, ";fills=over"),
                (true, true, ";fills=over;gap=p3"),
            ] {
                let mut backend = CrosstermRender::capturing();
                backend.borders = Some(Features {
                    arm_colors,
                    overlay_fills,
                    overlay_gap,
                    ..Features::ALL
                });
                backend.border(Point::ZERO, edge, 1, 2)?;
                assert_eq!(
                    backend.pending,
                    format!(
                        "\x1b[1;1H\x1bP1+bcell-border;junction;768;110;196;32;fg;1;0;cell;cell;182430;182430;1;2{suffix}\x1b\\"
                    )
                    .as_bytes()
                );
            }
        }
        Ok(())
    }

    #[test]
    fn unsupported_fills_square_the_joint_and_no_color_masks_theme_ink() {
        let change = Change::Joints {
            mask: 3,
            round: true,
            radius: Some(96),
            outside: Some(itty_protocol::Outside::Rgb(1, 2, 3)),
        };
        assert!(supported_change(Features::default(), true, change).is_none());
        assert_eq!(
            supported_change(
                Features {
                    round: true,
                    ..Features::default()
                },
                true,
                change
            ),
            Some(Change::Joints {
                mask: 3,
                round: false,
                radius: None,
                outside: None,
            })
        );
        assert!(matches!(
            supported_change(Features::ALL, false, change),
            Some(Change::Joints {
                outside: Some(itty_protocol::Outside::Default),
                ..
            })
        ));
    }

    #[test]
    fn an_apc_string_wraps_its_payload() {
        let mut out = Vec::new();
        encode_apc(&mut out, "itty:mark:7");
        assert_eq!(out, b"\x1b_itty:mark:7\x1b\\");
    }

    #[test]
    fn a_copy_is_one_osc_52_string() -> io::Result<()> {
        let mut out = Vec::new();
        encode_copy(&mut out, "hi")?;
        assert_eq!(out, b"\x1b]52;c;aGk=\x1b\\");
        Ok(())
    }

    #[test]
    fn a_style_sets_only_what_changed_since_the_last() -> Result<()> {
        use crate::style::{Attr, AttrSet};

        let plain = ResolvedStyle::new(Color::White, Color::Black, AttrSet::default());
        let red = ResolvedStyle {
            fg: Color::Rgb { r: 255, g: 0, b: 9 },
            ..plain
        };
        let bold = ResolvedStyle {
            attrs: AttrSet::new(Attr::Bold).with(Attr::Underline),
            ..red
        };
        let mut backend = CrosstermRender::default();
        backend.color = true;
        for style in [plain, red, red, bold, plain] {
            backend.style(&style)?;
        }
        assert_eq!(
            String::from_utf8_lossy(&backend.pending),
            concat!(
                "\x1b[0;38;5;15;48;5;0m",
                "\x1b[38;2;255;0;9m",
                "\x1b[0;1;4;38;2;255;0;9;48;5;0m",
                "\x1b[0;38;5;15;48;5;0m",
            )
        );
        backend.reset()?;
        backend.style(&red)?;
        assert_eq!(
            String::from_utf8_lossy(&backend.pending),
            "\x1b[0;38;2;255;0;9;48;5;0m",
            "a frame starts with no style set"
        );
        backend.reset()?;
        backend.color = false;
        for style in [plain, red, red, bold, plain] {
            backend.style(&style)?;
        }
        assert_eq!(backend.pending, b"\x1b[0m\x1b[0;1;4m\x1b[0m");
        Ok(())
    }

    #[test]
    fn text_after_ascii_on_its_row_moves_no_cursor() -> Result<()> {
        let mut backend = CrosstermRender::default();
        backend.text(Point { x: 1, y: 0 }, "ab").unwrap();
        backend.text(Point { x: 3, y: 0 }, "cd").unwrap();
        // A wide glyph leaves the cursor where the terminal puts it.
        backend.text(Point { x: 5, y: 0 }, "界").unwrap();
        backend.text(Point { x: 7, y: 0 }, "e").unwrap();
        assert_eq!(
            String::from_utf8_lossy(&backend.pending),
            "\x1b[1;2Habcd界\x1b[1;8He"
        );
        backend.reset()?;
        backend.text(Point { x: 8, y: 0 }, "f").unwrap();
        assert_eq!(
            String::from_utf8_lossy(&backend.pending),
            "\x1b[1;9Hf",
            "a frame starts with the cursor unknown"
        );
        Ok(())
    }

    #[test]
    fn terminal_frame_batches_text_and_shifts_until_flush() -> Result<()> {
        let mut backend = CrosstermRender::default();
        backend.text(Point { x: 1, y: 2 }, "hi").unwrap();
        backend.shift_chars(Point { x: 3, y: 2 }, 2)?;
        backend.shift_lines(2, 4, -1)?;
        let expected = b"\x1b[3;2Hhi\x1b[3;4H\x1b[2@\x1b[3;5r\x1b[3;1H\x1b[1S\x1b[r";
        assert_eq!(backend.pending, expected);

        let mut capture = FrameCapture::default();
        flush_frame(&mut capture, &mut backend.pending).unwrap();
        assert_eq!(capture.bytes, expected);
        assert_eq!((capture.writes, capture.flushes), (1, 1));
        assert!(backend.pending.is_empty());

        backend.text(Point::default(), "discarded").unwrap();
        backend.reset()?;
        assert!(backend.pending.is_empty());
        Ok(())
    }

    #[test]
    fn terminal_frame_failure_discards_bytes_before_a_fresh_retry() {
        for fail_after in [None, Some(3)] {
            let mut capture = FrameCapture {
                fail_after,
                fail_flush: fail_after.is_none(),
                ..FrameCapture::default()
            };
            let mut pending = b"first frame".to_vec();
            assert!(flush_frame(&mut capture, &mut pending).is_err());
            assert!(
                pending.is_empty(),
                "failed output must not survive for drop or retry"
            );
            assert_eq!(
                capture.bytes,
                if fail_after.is_some() {
                    &b"fir"[..]
                } else {
                    &b"first frame"[..]
                }
            );

            capture.bytes.clear();
            capture.fail_after = None;
            capture.fail_flush = false;
            pending.extend_from_slice(b"fresh frame");
            flush_frame(&mut capture, &mut pending).unwrap();
            assert_eq!(capture.bytes, b"fresh frame");
        }
    }

    fn text_run(x: u32, y: u32, text: &str) -> PositionedTextRun<'_> {
        PositionedTextRun {
            location: Point { x, y },
            text,
        }
    }

    #[test]
    fn positioned_text_runs_split_after_wide_graphemes() {
        let runs: Vec<_> = positioned_text_runs(Point { x: 5, y: 2 }, "a界bc").collect();

        assert_eq!(
            runs,
            vec![
                text_run(5, 2, "a"),
                text_run(6, 2, "界"),
                text_run(8, 2, "bc"),
            ]
        );
    }

    #[test]
    fn positioned_text_runs_keep_combining_graphemes_in_run() {
        let runs: Vec<_> = positioned_text_runs(Point { x: 1, y: 3 }, "e\u{0301}x").collect();

        assert_eq!(runs, vec![text_run(1, 3, "e\u{0301}x")]);
    }

    #[test]
    fn positioned_text_runs_skip_zero_width_without_losing_columns() {
        let runs: Vec<_> = positioned_text_runs(
            Point { x: 0, y: 2 },
            "\u{200b}a\u{200b}b\u{0301}界\u{200b}x",
        )
        .collect();
        assert_eq!(
            runs,
            [
                text_run(0, 2, "a"),
                text_run(1, 2, "b\u{0301}"),
                text_run(2, 2, "界"),
                text_run(4, 2, "x"),
            ]
        );
        assert!(
            positioned_text_runs(Point::default(), "\u{200b}")
                .next()
                .is_none()
        );
    }

    #[test]
    fn positioned_text_runs_saturate_coordinates() {
        let runs: Vec<_> = positioned_text_runs(
            Point {
                x: u32::MAX - 1,
                y: 0,
            },
            "界x",
        )
        .collect();
        assert_eq!(
            runs,
            [text_run(u32::MAX - 1, 0, "界"), text_run(u32::MAX, 0, "x")]
        );
    }

    #[test]
    fn graphics_sync_uploads_once_updates_placement_and_gcs_stale_images() -> Result<()> {
        use std::{slice::from_ref, sync::Arc};

        use crate::render::GraphicId;

        let id = GraphicId::new(77).expect("valid id");
        let rgba = Arc::new(vec![255u8; 4 * 4 * 4]);
        let mut placement = GraphicPlacement {
            id,
            revision: 1,
            rgba,
            width: 4,
            height: 4,
            cols: 4,
            rows: 2,
            src_x: 0,
            src_y: 0,
            src_width: 0,
            src_height: 0,
        };

        let mut backend = CrosstermRender::default();
        backend.sync_graphics(from_ref(&placement))?;
        let first = String::from_utf8(backend.pending.clone()).expect("utf8 wire bytes");
        assert!(first.contains("\x1b_Ga=t,f=32,o=z,s=4,v=4,i=77,q=2,m=0;"));
        assert!(first.contains("\x1b_Ga=p,U=1,i=77,c=4,r=2,q=2\x1b\\"));

        // Identical second frame emits zero bytes.
        backend.reset()?;
        backend.sync_graphics(from_ref(&placement))?;
        assert!(backend.pending.is_empty());

        // Panning (crop update on same revision) emits only a=p, no pixel
        // upload.
        placement.src_x = 1;
        placement.src_y = 1;
        placement.src_width = 2;
        placement.src_height = 2;
        backend.reset()?;
        backend.sync_graphics(from_ref(&placement))?;
        let panned = String::from_utf8(backend.pending.clone()).expect("utf8 wire bytes");
        assert!(!panned.contains("a=t"));
        assert_eq!(
            panned,
            "\x1b_Ga=p,U=1,i=77,c=4,r=2,x=1,y=1,w=2,h=2,q=2\x1b\\"
        );

        // Dropping the image from the frame deletes it in the terminal.
        backend.reset()?;
        backend.sync_graphics(&[])?;
        assert_eq!(backend.pending, b"\x1b_Ga=d,d=I,i=77,q=2\x1b\\");

        // Replacing one image with another deletes the stale ID before
        // transmitting the new image so terminal stores free slots first.
        backend.reset()?;
        backend.sync_graphics(from_ref(&placement))?;
        let next_id = GraphicId::new(88).expect("valid id");
        let replacement = GraphicPlacement {
            id: next_id,
            ..placement
        };
        backend.reset()?;
        backend.sync_graphics(from_ref(&replacement))?;
        let swap = String::from_utf8(backend.pending.clone()).expect("utf8 wire bytes");
        let del_pos = swap
            .find("\x1b_Ga=d,d=I,i=77,q=2\x1b\\")
            .expect("stale deletion emitted");
        let tx_pos = swap
            .find("\x1b_Ga=t,f=32,o=z,s=4,v=4,i=88,q=2,m=0;")
            .expect("new image transmitted");
        assert!(
            del_pos < tx_pos,
            "stale image must be deleted before new upload: {swap:?}"
        );
        Ok(())
    }

    #[test]
    fn placeholder_text_runs_keep_diacritics_intact_across_columns() {
        let row = "\u{10EEEE}\u{0305}\u{0305}\u{10EEEE}\u{0305}\u{030D}";
        let runs: Vec<_> = positioned_text_runs(Point { x: 2, y: 1 }, row).collect();
        assert_eq!(runs, vec![text_run(2, 1, row)]);
    }

    #[test]
    fn synchronized_frame_wraps_non_empty_frames_and_skips_empty_flushes() {
        let mut capture = FrameCapture::default();
        let mut empty = Vec::new();
        flush_synchronized_frame(&mut capture, &mut empty).unwrap();
        assert_eq!((capture.writes, capture.flushes), (0, 0));
        assert!(capture.bytes.is_empty());

        // Small frame lands in a single write wrapped in BSU/ESU.
        let mut small = b"\x1b_Ga=p,U=1,i=1,c=8,r=4,x=2,w=16,h=16,q=2\x1b\\".to_vec();
        flush_synchronized_frame(&mut capture, &mut small).unwrap();
        assert!(small.is_empty());
        assert_eq!((capture.writes, capture.flushes), (1, 1));
        assert_eq!(
            capture.bytes,
            b"\x1b[?2026h\x1b_Ga=p,U=1,i=1,c=8,r=4,x=2,w=16,h=16,q=2\x1b\\\x1b[?2026l"
        );

        // Large frame (> SYNC_STACK_LIMIT) also wraps cleanly in BSU/ESU.
        capture.bytes.clear();
        capture.writes = 0;
        capture.flushes = 0;
        let payload = vec![b'A'; SYNC_STACK_LIMIT + 17];
        let mut large = payload.clone();
        flush_synchronized_frame(&mut capture, &mut large).unwrap();
        assert!(large.is_empty());
        assert_eq!(capture.flushes, 1);
        assert!(capture.bytes.starts_with(SYNC_BEGIN));
        assert!(capture.bytes.ends_with(SYNC_END));
        assert_eq!(
            &capture.bytes[SYNC_BEGIN.len()..capture.bytes.len() - SYNC_END.len()],
            payload.as_slice()
        );
    }

    #[test]
    fn large_kitty_upload_uses_local_temp_file_when_enabled_and_cleans_up_on_reset() -> Result<()> {
        use std::{slice::from_ref, sync::Arc};

        use crate::render::GraphicId;

        let id = GraphicId::new(91).expect("valid id");
        // 64x64 RGBA8 = 16,384 bytes (meets KITTY_TEMP_FILE_THRESHOLD).
        let rgba: Vec<u8> = (0..(64 * 64 * 4)).map(|i| (i % 251) as u8).collect();
        let placement = GraphicPlacement {
            id,
            revision: 1,
            rgba: Arc::new(rgba.clone()),
            width: 64,
            height: 64,
            cols: 8,
            rows: 4,
            src_x: 0,
            src_y: 0,
            src_width: 0,
            src_height: 0,
        };

        // Without local transport, large uploads stay chunked zlib t=d.
        let mut direct_backend = CrosstermRender::with_kitty_transport(KittyTransport::Direct);
        direct_backend.sync_graphics(from_ref(&placement))?;
        let direct_wire = String::from_utf8(direct_backend.pending.clone()).expect("utf8 wire");
        assert!(direct_wire.contains("\x1b_Ga=t,f=32,o=z,s=64,v=64,i=91,q=2,m="));
        assert!(direct_backend.pending_uploads.is_empty());

        // With local temp file support, large uploads emit a single t=t APC
        // pointing to a private temp file containing the exact raw RGBA8 bytes.
        let mut temp_backend = CrosstermRender::with_kitty_transport(KittyTransport::LocalTempFile);
        temp_backend.sync_graphics(from_ref(&placement))?;
        let wire = String::from_utf8(temp_backend.pending.clone()).expect("utf8 wire");
        let prefix = "\x1b_Ga=t,f=32,t=t,s=64,v=64,i=91,q=2;";
        assert!(wire.starts_with(prefix), "unexpected wire: {wire}");
        assert_eq!(temp_backend.pending_uploads.len(), 1);
        let PendingUpload::TempFile(path) = &temp_backend.pending_uploads[0] else {
            panic!("expected temp file upload");
        };
        let path = path.clone();
        assert!(path.to_string_lossy().contains("tty-graphics-protocol"));
        let rest = &wire[prefix.len()..];
        let b64 = rest.split("\x1b\\").next().expect("ST terminator");
        let decoded_path =
            String::from_utf8(BASE64.decode(b64).expect("base64 path")).expect("utf8 path");
        assert_eq!(PathBuf::from(decoded_path), path);
        assert_eq!(fs::read(&path).expect("read temp file"), rgba);

        // Resetting an unflushed frame removes the orphaned temp file.
        temp_backend.reset()?;
        assert!(!path.exists(), "reset must clean up unflushed temp file");

        // With POSIX shared memory support, large uploads emit t=s and unlink
        // cleanly if the frame is reset before flushing.
        #[cfg(unix)]
        {
            let mut shm_backend =
                CrosstermRender::with_kitty_transport(KittyTransport::SharedMemory);
            shm_backend.sync_graphics(from_ref(&placement))?;
            let shm_wire = String::from_utf8(shm_backend.pending.clone()).expect("utf8 wire");
            let shm_prefix = "\x1b_Ga=t,f=32,t=s,s=64,v=64,i=91,q=2;";
            assert!(
                shm_wire.starts_with(shm_prefix),
                "unexpected wire: {shm_wire}"
            );
            assert_eq!(shm_backend.pending_uploads.len(), 1);
            let PendingUpload::Shm(name) = &shm_backend.pending_uploads[0] else {
                panic!("expected shm upload");
            };
            let name = name.clone();
            let rest = &shm_wire[shm_prefix.len()..];
            let b64 = rest.split("\x1b\\").next().expect("ST terminator");
            let decoded_name =
                String::from_utf8(BASE64.decode(b64).expect("base64 shm")).expect("utf8 shm");
            assert_eq!(decoded_name, name);
            shm_backend.reset()?;
            {
                use rustix::shm::{Mode, OFlags, open};
                assert!(
                    open(&name, OFlags::RDONLY, Mode::empty()).is_err(),
                    "reset must unlink unflushed shm object"
                );
            }
        }
        Ok(())
    }
}
