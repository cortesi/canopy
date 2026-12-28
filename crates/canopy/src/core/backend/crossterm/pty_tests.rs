//! Run the real reader and controller in a private PTY. The parent plays a
//! terminal with deliberately inconsistent pixel dimensions. No global tty,
//! NO_COLOR setting or competing reader is shared with the test harness.

use std::{
    env,
    error::Error,
    fs::File,
    io::{self, Read, Write},
    os::unix::process::CommandExt,
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

use futures::{StreamExt, executor::block_on};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    process::{Pid, Signal, kill_process, setsid},
};
use rustix_openpty::{
    openpty,
    rustix::termios::{Winsize, tcsetwinsize},
};
use xterm::event::{Event, KeyCode, session::InputEvent};

use super::{
    CrosstermControl, CrosstermRender, RunOptions, TerminalSession, apply_session, runloop,
    translate_result,
};
use crate::{
    Canopy, CanopyBuilder, Context, ViewContext, Widget, error,
    geom::Size,
    input::key::Key,
    layout::{FrameMode, Layout},
    render::Render,
    runtime::{
        FrameFallback, FrameMouse, FramePitchSource, FramePreference, FrameProbe, FrameSession,
        ProbeSource, TurnInput,
    },
};

type TestResult = Result<(), Box<dyn Error>>;

const CHILD: &str = "CANOPY_TEST_SESSION_PTY";
const DA1: &str = "\x1b[?6c";
const END: &str = "\x1b[?1049l";
const BORDERS: &str = itty_protocol::REPLY;
const RESIZE: &str = "\x1b[16t\x1bP1+bcell-border;q\x1b\\\x1b[c";
const MODES: &str = "\x1b[?1006;2$y\x1b[?1016;2$y";
const PITCH: &str = "\x1b[6;18;9t";
const CONFIRM: &str = "\x1b[?1006h\x1b[?1016h\x1b[?1016$p\x1b[c";
const START: &str = "\x1b[?1000h\x1b[?1002h\x1b[?1003h";
const STOP: &str = "\x1b[?1003l\x1b[?1002l\x1b[?1000l";
const FRAME: &str = "\x1b[?2026h";
const FRAME_END: &str = "\x1b[?2026l";
const KEY: &str = "[key]";

/// Read one event from the exact stream used for discovery.
fn next(session: &mut TerminalSession<CrosstermControl>) -> io::Result<InputEvent> {
    block_on(session.next()).ok_or_else(|| io::Error::other("terminal closed"))?
}

/// Apply the measurements just as the terminal loop does and check that the
/// selected geometry and the output policy agree.
fn publish(
    canopy: &mut Canopy,
    renderer: &mut CrosstermRender,
    host: &CrosstermControl,
    mode: FrameMode,
) -> Result<FrameSession, Box<dyn Error>> {
    apply_session(canopy, renderer, host)?;
    let frame = canopy.frame_session();
    assert_eq!(frame.mode, mode);
    assert_eq!(canopy.frame_mode(), mode);
    assert_eq!(renderer.native_frames, mode != FrameMode::Glyphs);
    assert_eq!(frame.pitch, host.probe.pitch);
    assert!(!frame.headless);
    assert!(!frame.color);
    assert_eq!(frame.graphics_probe, ProbeSource::Unprobed);
    assert!(!canopy.graphics().kitty_placeholders);
    Ok(frame)
}

/// An override takes effect only once all commands in the turn have run.
fn prefer(
    canopy: &mut Canopy,
    preference: FramePreference,
) -> Result<FrameSession, Box<dyn Error>> {
    let before = canopy.frame_session();
    canopy.with_root_context(|ctx| {
        ctx.set_frame_preference(preference)?;
        assert_eq!(ctx.frame_session(), before);
        assert!(ctx.set_frame_preview(FrameMode::Precise).is_err());
        Ok(())
    })?;
    assert!(canopy.turn(TurnInput::Prepare)?.frame.is_some());
    let frame = canopy.frame_session();
    assert_eq!(frame.preference, preference);
    assert_eq!(frame.mouse, before.mouse);
    Ok(frame)
}

/// Child-side assertions. Each resume repeats discovery on the original
/// input stream. A fresh reply is required even when pixels start enabled.
fn child() -> TestResult {
    let options = RunOptions {
        probe_timeout: Duration::from_secs(1),
        ..RunOptions::default()
    };
    let mut session = TerminalSession::new(Box::new(CrosstermControl::new(options)))?;
    let mut canopy = CanopyBuilder::new().build()?;
    canopy.set_screen_size(Size::new(80, 24))?;
    let mut renderer = CrosstermRender::default();
    check_override(&mut canopy, &mut renderer, &session.backend)?;
    check_zoom(&mut canopy, &mut renderer, &mut session)?;
    check_resume(&mut canopy, &mut renderer, &mut session)?;

    // The ioctl says 721 pixels over 80 columns. It can size images but
    // cannot substitute for an exact reply.
    session.resume()?;
    assert_eq!(session.backend.probe.pitch, None);
    let unknown = publish(
        &mut canopy,
        &mut renderer,
        &session.backend,
        FrameMode::Glyphs,
    )?;
    assert_eq!(unknown.pitch_source, FramePitchSource::Unavailable);
    assert_eq!(unknown.fallback, Some(FrameFallback::UnusablePitch));
    assert_eq!(
        session.backend.probe.capabilities.cell_pixels,
        Some((9, 18))
    );
    assert!(!session.backend.precise());
    session.suspend()?;

    check_deadlines(session)
}

/// Switching to glyphs cancels the drag while keeping pixel reports.
fn check_override(
    canopy: &mut Canopy,
    renderer: &mut CrosstermRender,
    host: &CrosstermControl,
) -> TestResult {
    let active = publish(canopy, renderer, host, FrameMode::Precise)?;
    assert_eq!(active.probe, FrameProbe::Activation);
    assert_eq!(active.pitch, Some((9, 18)));
    assert_eq!(active.pitch_source, FramePitchSource::Report);
    assert_eq!(active.features, Some(itty_protocol::Features::ALL));
    assert_eq!(active.mouse, FrameMouse::Pixels);
    assert_eq!(active.pixel_confirmed, Some(true));
    assert_eq!(active.mouse_probe, ProbeSource::Fresh);
    canopy.with_root_context(|ctx| {
        ctx.capture_mouse()?;
        Ok(())
    })?;
    let requested = prefer(canopy, FramePreference::Glyphs)?;
    assert_eq!(requested.mode, FrameMode::Glyphs);
    assert_eq!(requested.fallback, Some(FrameFallback::Requested));
    canopy.with_root_context(|ctx| {
        assert!(!ctx.has_mouse_capture());
        Ok(())
    })?;
    Ok(())
}

/// A font change remeasures pitch without dropping the application choice.
fn check_zoom(
    canopy: &mut Canopy,
    renderer: &mut CrosstermRender,
    session: &mut TerminalSession<CrosstermControl>,
) -> TestResult {
    for expected in ['a', 'b'] {
        assert!(
            matches!(next(session)?,InputEvent::Event(Event::Key(k)) if k.code==KeyCode::Char(expected))
        );
    }
    assert!(matches!(next(session)?,InputEvent::Event(Event::Paste(text)) if text==BORDERS));
    assert!(matches!(next(session)?,InputEvent::Pixels(m) if m.x==179 && m.y==36));
    session.backend.resize((80, 24))?;
    let zoom = publish(canopy, renderer, &session.backend, FrameMode::Glyphs)?;
    assert_eq!(zoom.pitch, Some((18, 36)));
    assert_eq!(zoom.probe, FrameProbe::Resize);
    assert_eq!(zoom.borders_probe, ProbeSource::Fresh);
    assert_eq!(zoom.mouse_probe, ProbeSource::Retained);
    assert_eq!(zoom.mouse, FrameMouse::Pixels);
    assert_eq!(zoom.pixel_confirmed, Some(true));
    assert!(
        matches!(next(session)?,InputEvent::Event(Event::Key(k)) if k.code==KeyCode::Char('k'))
    );
    session.suspend()?;
    Ok(())
}

/// Automatic selection uses the latest confirmation and border features.
fn check_resume(
    canopy: &mut Canopy,
    renderer: &mut CrosstermRender,
    session: &mut TerminalSession<CrosstermControl>,
) -> TestResult {
    // Failure to confirm requires an explicit return to cells.
    session.resume()?;
    let resumed = publish(canopy, renderer, &session.backend, FrameMode::Glyphs)?;
    assert_eq!(resumed.probe, FrameProbe::Resume);
    assert_eq!(resumed.mouse_probe, ProbeSource::Fresh);
    assert_eq!(resumed.pixels, Some(1));
    assert_eq!(resumed.mouse, FrameMouse::Cells);
    assert_eq!(resumed.pixel_confirmed, Some(false));
    assert_eq!(
        prefer(canopy, FramePreference::Auto)?.mode,
        FrameMode::Gutters
    );
    assert!(matches!(next(session)?,InputEvent::Event(Event::Mouse(m)) if m.column==3 && m.row==1));
    // A host change can leave both the screen size and pitch unchanged.
    prefer(canopy, FramePreference::Glyphs)?;
    session.backend.resize((80, 24))?;
    let changed = publish(canopy, renderer, &session.backend, FrameMode::Glyphs)?;
    assert_eq!(changed.pitch, Some((9, 18)));
    assert_eq!(changed.pixel_confirmed, None);
    assert_eq!(changed.pixels, Some(1));
    assert!(
        changed
            .features
            .is_some_and(|features| !features.junction_style && features.overlay_gap)
    );
    let auto = prefer(canopy, FramePreference::Auto)?;
    assert_eq!(auto.mode, FrameMode::Glyphs);
    assert_eq!(auto.fallback, Some(FrameFallback::MissingFeature));
    session.suspend()?;

    Ok(())
}

/// Compare the same delay against the two discovery deadlines.
fn check_deadlines(mut session: TerminalSession<CrosstermControl>) -> TestResult {
    // A 300 ms DA1 fence misses the default deadline. The delayed reply
    // cannot activate borders, and a following key must still arrive once.
    session.backend.options.probe_timeout = RunOptions::default().probe_timeout;
    session.resume()?;
    let incomplete = session.backend.frame_session(false);
    assert_eq!(incomplete.features, None);
    assert_eq!(incomplete.fallback, Some(FrameFallback::IncompleteProbe));
    assert!(
        matches!(next(&mut session)?,InputEvent::Event(Event::Key(k)) if k.code==KeyCode::Char('z'))
    );
    session.suspend()?;

    session.backend.options.probe_timeout = Duration::from_secs(1);
    session.resume()?;
    assert!(session.backend.precise());
    session.suspend()?;

    session.backend.options.force_glyphs = true;
    session.resume()?;
    let forced = session.backend.frame_session(false);
    assert_eq!(forced.borders_probe, ProbeSource::Unprobed);
    assert_eq!(forced.mouse_probe, ProbeSource::Unprobed);
    assert_eq!(forced.mouse, FrameMouse::Cells);
    assert_eq!(forced.fallback, Some(FrameFallback::Startup));
    session.suspend()?;
    Ok(())
}

/// Fills the screen with a letter that each key advances, and marks each key
/// on the terminal, so the parent knows that the application took it.
struct Letter(u8);

impl Widget for Letter {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }

    fn accepts_key(&self, _key: Key, _ctx: &dyn ViewContext) -> bool {
        true
    }

    fn on_key(&mut self, _key: Key, _ctx: &mut dyn Context) -> error::Result<()> {
        self.0 += 1;
        translate_result(io::stderr().write_all(KEY.as_bytes()))
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> error::Result<()> {
        render.fill("", ctx.view().outer_rect_local(), self.0.into())
    }
}

/// Reap the child even on a timeout or failed byte assertion.
struct Peer {
    child: Child,
    terminal: File,
    buffered: String,
}

impl Drop for Peer {
    fn drop(&mut self) {
        drop(self.child.kill());
        drop(self.child.wait());
    }
}

impl Peer {
    /// Run `test` again as a child in a terminal of `size`.
    fn start(test: &str, size: Winsize) -> io::Result<Self> {
        let pty = openpty(None, Some(&size))?;
        let mut command = Command::new(env::current_exe()?);
        command
            .args([
                "--exact",
                &format!("core::backend::crossterm::pty_tests::{test}"),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("NO_COLOR", "1")
            .stdin(pty.user.try_clone()?)
            .stdout(pty.user.try_clone()?)
            .stderr(pty.user);
        // SAFETY: setsid is async-signal-safe. The child must not inherit a
        // controlling tty, since window_size probes /dev/tty before stdout.
        unsafe {
            command.pre_exec(|| setsid().map(drop).map_err(Into::into));
        }
        Ok(Self {
            child: command.spawn()?,
            terminal: pty.controller.into(),
            buffered: String::new(),
        })
    }

    /// Bound both elapsed time and transcript volume, preserving bytes that
    /// arrive after the requested marker in the same read.
    fn through(&mut self, marker: &str) -> io::Result<String> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(end) = self.buffered.find(marker) {
                return Ok(self.buffered.drain(..end + marker.len()).collect());
            }
            let wait = deadline.saturating_duration_since(Instant::now());
            let mut fds = [PollFd::new(&self.terminal, PollFlags::IN)];
            let timeout = Timespec {
                tv_sec: wait.as_secs() as i64,
                tv_nsec: wait.subsec_nanos().into(),
            };
            if self.buffered.len() > 16384 || wait.is_zero() || poll(&mut fds, Some(&timeout))? == 0
            {
                return Err(io::Error::other(format!(
                    "waiting for {marker:?}, got {:?}",
                    self.buffered
                )));
            }
            let mut bytes = [0; 1024];
            let n = self.terminal.read(&mut bytes).map_err(|error| {
                io::Error::other(format!(
                    "read failed before {marker:?}: {error}, got {:?}",
                    self.buffered
                ))
            })?;
            if n == 0 {
                return Err(io::Error::other(format!(
                    "child stopped before {marker:?}, got {:?}",
                    self.buffered
                )));
            }
            self.buffered
                .push_str(&String::from_utf8_lossy(&bytes[..n]));
        }
    }

    fn discovery(&mut self) -> io::Result<()> {
        let sent = self.through("\x1b[c")?;
        assert!(
            sent.ends_with("\x1b[?1006$p\x1b[?1016$p\x1b[16t\x1bP1+bcell-border;q\x1b\\\x1b[c"),
            "{sent:?}"
        );
        assert!(!sent.contains("\x1b[?1000h"), "early tracking: {sent:?}");
        assert!(!sent.contains("\x1b_G"), "Kitty under NO_COLOR: {sent:?}");
        Ok(())
    }

    /// Resize the terminal. Without a controlling tty the child gets no
    /// signal of its own, so send it.
    fn resize(&self, (columns, rows): (u16, u16)) -> io::Result<()> {
        tcsetwinsize(&self.terminal, grid(columns, rows))?;
        kill_process(Pid::from_child(&self.child), Signal::WINCH)?;
        Ok(())
    }

    /// Answer the next discovery with its fence alone, and return what the
    /// child wrote before it.
    fn fence(&mut self) -> io::Result<String> {
        let sent = self.through("\x1b[c")?;
        write!(self.terminal, "{DA1}")?;
        Ok(sent)
    }

    fn confirm(&mut self, mode: u8) -> io::Result<()> {
        let sent = self.through("\x1b[c")?;
        assert_eq!(sent, CONFIRM);
        write!(self.terminal, "\x1b[?1016;{mode}$y{DA1}")
    }
}

/// A window of `columns` by `rows` that reports no pixels.
fn grid(columns: u16, rows: u16) -> Winsize {
    Winsize {
        ws_col: columns,
        ws_row: rows,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

#[test]
fn a_terminal_over_the_render_limits_draws_nothing_until_it_fits_again() -> TestResult {
    if env::var_os(CHILD).is_some() {
        let mut canopy = CanopyBuilder::new().build()?;
        canopy.replace_root(Letter(b'A'))?;
        let options = RunOptions {
            interrupt_dump: false,
            desktop: false,
            force_glyphs: true,
            probe_timeout: Duration::from_secs(5),
            ..RunOptions::default()
        };
        assert_eq!(runloop(canopy, options)?, 130);
        return Ok(());
    }
    let mut peer = Peer::start(
        "a_terminal_over_the_render_limits_draws_nothing_until_it_fits_again",
        grid(12, 3),
    )?;
    peer.fence()?;
    let first = peer.through(FRAME_END)?;
    assert_eq!(first.matches('A').count(), 12 * 3, "{first:?}");
    // One size over each limit: the width, the height, and the cell count.
    for (letter, over, fits) in [
        ('B', (2049, 50), (20, 5)),
        ('C', (100, 2049), (12, 3)),
        ('D', (1500, 700), (20, 5)),
    ] {
        peer.resize(over)?;
        peer.fence()?;
        write!(peer.terminal, "x")?;
        let mut held = peer.through(KEY)?;
        peer.resize(fits)?;
        held += &peer.fence()?;
        assert!(!held.contains(FRAME), "{over:?}: {held:?}");
        let frame = peer.through(FRAME_END)?;
        assert_eq!(
            frame.matches(letter).count(),
            usize::from(fits.0) * usize::from(fits.1),
            "{over:?}: {frame:?}"
        );
    }
    write!(peer.terminal, "\x03")?;
    peer.through(END)?;
    assert!(peer.child.wait()?.success(), "{}", peer.buffered);
    Ok(())
}

#[test]
fn discovery_and_rollback_in_a_pty() -> TestResult {
    if env::var_os(CHILD).is_some() {
        return child();
    }
    let window = Winsize {
        ws_xpixel: 721,
        ws_ypixel: 432,
        ..grid(80, 24)
    };
    let mut peer = Peer::start("discovery_and_rollback_in_a_pty", window)?;
    peer.discovery()?;
    write!(
        peer.terminal,
        "a{MODES}{PITCH}{BORDERS}{DA1}b\x1b[200~{BORDERS}\x1b[201~"
    )?;
    peer.confirm(1)?;
    assert_eq!(peer.through(START)?, START);
    write!(peer.terminal, "\x1b[<0;179;36M")?;
    assert_eq!(peer.through("\x1b[c")?, format!("{STOP}{RESIZE}"));
    write!(peer.terminal, "\x1b[<0;88;8M\x1b[6;36;18t{BORDERS}{DA1}k")?;
    peer.confirm(1)?;
    let sent = peer.through(END)?;
    assert!(
        sent.starts_with(&format!("{START}{STOP}\x1b[?1016l\x1b[?1006l")),
        "{sent:?}"
    );

    peer.discovery()?;
    write!(
        peer.terminal,
        "\x1b[?1006;2$y\x1b[?1016;1$y{PITCH}{BORDERS}{DA1}"
    )?;
    peer.confirm(2)?;
    assert_eq!(
        peer.through(START)?,
        format!("\x1b[?1016l\x1b[?1006h{START}")
    );
    write!(peer.terminal, "\x1b[<0;4;2M")?;
    assert_eq!(peer.through("\x1b[c")?, format!("{STOP}{RESIZE}"));
    let missing_style = BORDERS.replace(",junction-style", "");
    write!(peer.terminal, "{PITCH}{missing_style}{DA1}")?;
    assert_eq!(
        peer.through(START)?,
        format!("\x1b[?1016l\x1b[?1006h{START}")
    );
    let sent = peer.through(END)?;
    assert!(
        sent.starts_with(&format!("{STOP}\x1b[?1006l\x1b[?1016h")),
        "{sent:?}"
    );

    peer.discovery()?;
    write!(peer.terminal, "{MODES}{BORDERS}{DA1}")?;
    let sent = peer.through(END)?;
    assert!(!sent.contains("\x1b[?1016h"), "{sent:?}");
    assert!(sent.contains(START));

    for long in [false, true] {
        peer.discovery()?;
        write!(peer.terminal, "{MODES}{PITCH}{BORDERS}")?;
        // Protocol fixture: the same 300 ms delay with two host deadlines.
        thread::sleep(Duration::from_millis(300));
        write!(peer.terminal, "{DA1}")?;
        if long {
            peer.confirm(1)?;
        } else {
            write!(peer.terminal, "z")?;
        }
        let sent = peer.through(END)?;
        assert!(sent.contains(START), "{sent:?}");
    }

    let sent = peer.through("\x1b[c")?;
    assert!(sent.ends_with("\x1b[16t\x1b[c"));
    assert!(!sent.contains("cell-border") && !sent.contains("$p"));
    write!(peer.terminal, "{DA1}")?;
    peer.through(END)?;
    assert!(peer.child.wait()?.success(), "{}", peer.buffered);
    Ok(())
}
