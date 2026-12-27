use std::{
    io::{self, Write},
    mem,
};

use crate::{
    Canopy,
    backend::crossterm::CrosstermRender,
    error::{Error, Result},
    geom::Point,
    render::RenderBackend,
    style::ResolvedStyle,
};

/// A terminal renderer writing synchronized frames to memory. Keep one
/// instance in place across turns so Canopy can reuse its output baseline.
pub struct TerminalOutput(CrosstermRender);

impl Default for TerminalOutput {
    fn default() -> Self {
        Self(CrosstermRender::capturing())
    }
}

impl TerminalOutput {
    /// Emit the published frame against the last successful output.
    pub fn emit(&mut self, app: &mut Canopy) -> Result<Vec<u8>> {
        app.emit_frame(&mut self.0)?;
        Ok(mem::take(&mut self.0.capture().bytes))
    }

    /// Interrupt one frame after `limit` bytes and keep the recovery writes.
    pub fn interrupt(&mut self, app: &mut Canopy, limit: usize) -> Result<Vec<u8>> {
        self.0.capture().fail_after = Some(limit);
        let result = app.emit_frame(&mut self.0);
        let capture = self.0.capture();
        capture.fail_after = None;
        let bytes = mem::take(&mut capture.bytes);
        match result {
            Err(Error::TerminalIo(_)) => Ok(bytes),
            Err(error) => Err(error),
            Ok(()) => Err(Error::Invalid("frame completed before interruption".into())),
        }
    }

    /// Encode the last emitted graphics and cells in full, including live
    /// motion.
    pub fn repaint(app: &Canopy) -> Result<Vec<u8>> {
        let buf = app
            .last_emitted()
            .ok_or_else(|| Error::Invalid("no emitted frame".into()))?;
        let mut backend = CrosstermRender::capturing();
        backend.sync_graphics(buf.graphics())?;
        buf.emit(&mut backend)?;
        RenderBackend::flush(&mut backend)?;
        Ok(mem::take(&mut backend.capture().bytes))
    }
}

/// Test writer shared with the packet-level tests.
#[derive(Default)]
pub(crate) struct FrameCapture {
    /// All successful writes.
    pub(crate) bytes: Vec<u8>,
    /// Number of attempted writes.
    pub(crate) writes: usize,
    /// Number of attempted flushes.
    pub(crate) flushes: usize,
    /// Byte count at which one write fails, leaving recovery possible.
    pub(crate) fail_after: Option<usize>,
    /// Fail flushes even if all bytes were accepted.
    pub(crate) fail_flush: bool,
}

impl Write for FrameCapture {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.writes += 1;
        let len = self.fail_after.map_or(bytes.len(), |limit| {
            limit.saturating_sub(self.bytes.len()).min(bytes.len())
        });
        if len == 0 && !bytes.is_empty() {
            self.fail_after = None;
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

/// A render backend for testing, which logs the text it is asked to draw.
#[derive(Default)]
pub struct TestRender {
    /// Captured text fragments, in draw order.
    pub text: Vec<String>,
    /// Location and style of every text write since the last reset.
    pub writes: Vec<(Point, ResolvedStyle)>,
    /// Where the last emission parked the hidden terminal cursor.
    pub parked: Option<Point>,
    /// Style that applies to the next write.
    style: Option<ResolvedStyle>,
}

impl TestRender {
    /// Construct a backend with an empty capture buffer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Return true if no text has been captured.
    pub fn buf_empty(&self) -> bool {
        self.text.is_empty()
    }
}

impl RenderBackend for TestRender {
    fn reset(&mut self) -> Result<()> {
        self.text.clear();
        self.writes.clear();
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    fn style(&mut self, s: &ResolvedStyle) -> Result<()> {
        self.style = Some(*s);
        Ok(())
    }

    fn text(&mut self, loc: Point, txt: &str) -> Result<()> {
        if let Some(style) = self.style {
            self.writes.push((loc, style));
        }
        let txt = txt.trim();
        if !txt.is_empty() {
            self.text.push(txt.into());
        }
        Ok(())
    }

    fn park_cursor(&mut self, location: Option<Point>) -> Result<()> {
        if location.is_some() {
            self.parked = location;
        }
        Ok(())
    }
}
