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
use crossterm::{QueueableCommand as _, clipboard::CopyToClipboard, style};
use flate2::{Compression, write::ZlibEncoder};

use super::translate_result;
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
/// crossterm writes them: the named colors as palette indices.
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

/// Convert a terminal cell coordinate into the crossterm `u16` range.
fn cell_coord(value: u32) -> io::Result<u16> {
    u16::try_from(value).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "terminal coordinate exceeds u16",
        )
    })
}

/// Crossterm-backed render backend.
pub struct CrosstermRender {
    /// Stderr handle used for rendering output.
    fp: Stderr,
    /// Encoded commands for the current frame, discarded if emission fails.
    pending: Vec<u8>,
    /// Where the encoded commands leave the cursor, when that is known.
    cursor: Option<(u16, u16)>,
    /// The style the encoded commands set last this frame.
    style: Option<ResolvedStyle>,
    /// Kitty images currently uploaded to the terminal, keyed by image ID.
    uploaded: HashMap<u32, UploadedGraphic>,
    /// Whether the connected terminal verified local `t=t` temp-file transfers.
    local_temp_file: bool,
    /// Temporary upload files referenced by `self.pending` that have not yet
    /// been flushed to the terminal.
    pending_temp_files: Vec<PathBuf>,
}

impl Drop for CrosstermRender {
    fn drop(&mut self) {
        self.cleanup_pending_temp_files();
    }
}

impl CrosstermRender {
    /// Build a renderer with explicit support for local `t=t` temp-file Kitty
    /// uploads.
    pub(super) fn with_local_temp_file(local_temp_file: bool) -> Self {
        let mut renderer = Self::default();
        renderer.local_temp_file = local_temp_file;
        renderer
    }

    /// Delete any temporary Kitty transfer files that were queued into an
    /// unflushed or failed frame.
    fn cleanup_pending_temp_files(&mut self) {
        for path in self.pending_temp_files.drain(..) {
            drop(fs::remove_file(path));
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
    pub(super) fn clear_graphics(&mut self) -> io::Result<()> {
        if self.uploaded.is_empty() {
            return Ok(());
        }
        self.uploaded.clear();
        self.pending.extend_from_slice(b"\x1b_Ga=d,d=A,q=2\x1b\\");
        self.flush()
    }

    /// Flush pending output. On failure, drop tracked upload state so the next
    /// frame re-transmits cleanly.
    fn flush(&mut self) -> io::Result<()> {
        let result = flush_frame(&mut self.fp.lock(), &mut self.pending);
        if result.is_err() {
            self.uploaded.clear();
            self.cleanup_pending_temp_files();
        } else {
            self.pending_temp_files.clear();
        }
        result
    }

    /// Flush a visual frame wrapped in Mode 2026 Synchronized Output so Kitty
    /// graphics commands and cell updates apply atomically. On failure, drop
    /// tracked upload state so the next frame re-transmits cleanly.
    fn flush_synchronized(&mut self) -> io::Result<()> {
        let result = flush_synchronized_frame(&mut self.fp.lock(), &mut self.pending);
        if result.is_err() {
            self.uploaded.clear();
            self.cleanup_pending_temp_files();
        } else {
            self.pending_temp_files.clear();
        }
        result
    }

    /// Synchronize Kitty image uploads, virtual placements (`U=1`), and
    /// deletions for `graphics` into `self.pending`.
    fn encode_graphics_sync(&mut self, graphics: &[GraphicPlacement]) -> io::Result<()> {
        if graphics.is_empty() && self.uploaded.is_empty() {
            return Ok(());
        }
        let mut active_ids = HashSet::with_capacity(graphics.len());
        for placement in graphics {
            let id = placement.id.get();
            active_ids.insert(id);
            let existing = self.uploaded.get(&id).copied();
            let needs_upload = existing.is_none_or(|prev| {
                prev.revision != placement.revision
                    || prev.width != placement.width
                    || prev.height != placement.height
            });
            if needs_upload {
                let temp_file = encode_kitty_transmit(
                    &mut self.pending,
                    id,
                    placement.width,
                    placement.height,
                    &placement.rgba,
                    self.local_temp_file,
                )?;
                if let Some(path) = temp_file {
                    self.pending_temp_files.push(path);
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

        let stale: Vec<u32> = self
            .uploaded
            .keys()
            .copied()
            .filter(|id| !active_ids.contains(id))
            .collect();
        for id in stale {
            self.uploaded.remove(&id);
            write!(self.pending, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\")?;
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
        // Crossterm leaves colors out under NO_COLOR, and so does this.
        if !style::Colored::ansi_color_disabled_memoized() {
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

/// Emit a Kitty `a=t` upload for `rgba`: uses a zero-compression local temp
/// file (`t=t`) for large payloads when supported, falling back cleanly to
/// chunked zlib-compressed direct (`t=d`) transfer.
fn encode_kitty_transmit(
    out: &mut Vec<u8>,
    id: u32,
    width: u32,
    height: u32,
    rgba: &[u8],
    local_temp_file: bool,
) -> io::Result<Option<PathBuf>> {
    if local_temp_file
        && rgba.len() >= KITTY_TEMP_FILE_THRESHOLD
        && let Some(path) = try_write_kitty_temp_file(rgba)
    {
        if let Some(path_str) = path.to_str() {
            let encoded_path = BASE64.encode(path_str.as_bytes());
            write!(
                out,
                "\x1b_Ga=t,f=32,t=t,s={width},v={height},i={id},q=2;{encoded_path}\x1b\\"
            )?;
            return Ok(Some(path));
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
            fp: io::stderr(),
            pending: Vec::with_capacity(64 * 1024),
            cursor: None,
            style: None,
            uploaded: HashMap::new(),
            local_temp_file: false,
            pending_temp_files: Vec::new(),
        }
    }
}

impl RenderBackend for CrosstermRender {
    fn reset(&mut self) -> Result<()> {
        self.pending.clear();
        self.cleanup_pending_temp_files();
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

    #[derive(Default)]
    struct FrameCapture {
        bytes: Vec<u8>,
        writes: usize,
        flushes: usize,
        fail_after: Option<usize>,
        fail_flush: bool,
    }

    impl Write for FrameCapture {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            let len = self.fail_after.map_or(bytes.len(), |limit| {
                limit.saturating_sub(self.bytes.len()).min(bytes.len())
            });
            if len == 0 && !bytes.is_empty() {
                return Err(io::Error::other("injected frame write failure"));
            }
            self.bytes.extend_from_slice(&bytes[..len]);
            Ok(len)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushes += 1;
            if self.fail_flush {
                Err(io::Error::other("injected frame flush failure"))
            } else {
                Ok(())
            }
        }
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

        // Without local temp file support, large uploads stay chunked zlib t=d.
        let mut direct_backend = CrosstermRender::with_local_temp_file(false);
        direct_backend.sync_graphics(from_ref(&placement))?;
        let direct_wire = String::from_utf8(direct_backend.pending.clone()).expect("utf8 wire");
        assert!(direct_wire.contains("\x1b_Ga=t,f=32,o=z,s=64,v=64,i=91,q=2,m="));
        assert!(direct_backend.pending_temp_files.is_empty());

        // With local temp file support, large uploads emit a single t=t APC
        // pointing to a private temp file containing the exact raw RGBA8 bytes.
        let mut temp_backend = CrosstermRender::with_local_temp_file(true);
        temp_backend.sync_graphics(from_ref(&placement))?;
        let wire = String::from_utf8(temp_backend.pending.clone()).expect("utf8 wire");
        let prefix = "\x1b_Ga=t,f=32,t=t,s=64,v=64,i=91,q=2;";
        assert!(wire.starts_with(prefix), "unexpected wire: {wire}");
        assert_eq!(temp_backend.pending_temp_files.len(), 1);
        let path = temp_backend.pending_temp_files[0].clone();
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
        Ok(())
    }
}
