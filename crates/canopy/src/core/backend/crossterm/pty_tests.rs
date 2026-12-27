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
    process::setsid,
};
use rustix_openpty::{openpty, rustix::termios::Winsize};
use xterm::event::{Event, KeyCode, session::InputEvent};

use super::{CrosstermControl, CrosstermRender, RunOptions, TerminalSession, apply_session};
use crate::{CanopyBuilder, layout::FrameMode};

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

/// Read one event from the exact stream used for discovery.
fn next(session: &mut TerminalSession<CrosstermControl>) -> io::Result<InputEvent> {
    block_on(session.next()).ok_or_else(|| io::Error::other("terminal closed"))?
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
    let mut renderer = CrosstermRender::default();
    let mut check = |host: &CrosstermControl, mode| {
        apply_session(&mut canopy, &mut renderer, host);
        assert_eq!(canopy.frame_mode(), mode);
        assert_eq!(renderer.native_frames, mode != FrameMode::Glyphs);
        assert_eq!(canopy.frame_features().pitch, host.probe.pitch);
        assert!(!canopy.frame_features().color);
        assert!(!canopy.graphics().kitty_placeholders);
    };
    assert!(session.backend.precise());
    check(&session.backend, FrameMode::Precise);
    assert_eq!(session.backend.probe.pitch, Some((9, 18)));
    for expected in ['a', 'b'] {
        assert!(
            matches!(next(&mut session)?,InputEvent::Event(Event::Key(k)) if k.code==KeyCode::Char(expected))
        );
    }
    assert!(matches!(next(&mut session)?,InputEvent::Event(Event::Paste(text)) if text==BORDERS));
    assert!(matches!(next(&mut session)?,InputEvent::Pixels(m) if m.x==179 && m.y==36));
    session.backend.resize((80, 24))?;
    assert_eq!(session.backend.probe.pitch, Some((18, 36)));
    check(&session.backend, FrameMode::Precise);
    assert!(
        matches!(next(&mut session)?,InputEvent::Event(Event::Key(k)) if k.code==KeyCode::Char('k'))
    );
    session.suspend()?;

    // Failure to confirm requires an explicit return to cells.
    session.resume()?;
    assert!(!session.backend.precise());
    check(&session.backend, FrameMode::Gutters);
    assert!(
        matches!(next(&mut session)?,InputEvent::Event(Event::Mouse(m)) if m.column==3 && m.row==1)
    );
    // A host change can leave both the screen size and pitch unchanged.
    session.backend.resize((80, 24))?;
    assert_eq!(session.backend.probe.pitch, Some((9, 18)));
    check(&session.backend, FrameMode::Glyphs);
    session.suspend()?;

    // The ioctl says 721 pixels over 80 columns. It can size images but
    // cannot substitute for an exact reply.
    session.resume()?;
    assert_eq!(session.backend.probe.pitch, None);
    check(&session.backend, FrameMode::Glyphs);
    assert_eq!(
        session.backend.probe.capabilities.cell_pixels,
        Some((9, 18))
    );
    assert!(!session.backend.precise());
    session.suspend()?;

    check_deadlines(session)
}

/// Compare the same delay against the two discovery deadlines.
fn check_deadlines(mut session: TerminalSession<CrosstermControl>) -> TestResult {
    // A 300 ms DA1 fence misses the default deadline. The delayed reply
    // cannot activate borders, and a following key must still arrive once.
    session.backend.options.probe_timeout = RunOptions::default().probe_timeout;
    session.resume()?;
    assert!(!session.backend.probe.rules);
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
    assert!(!session.backend.probe.rules);
    session.suspend()?;
    Ok(())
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
    fn start() -> io::Result<Self> {
        let size = Winsize {
            ws_col: 80,
            ws_row: 24,
            ws_xpixel: 721,
            ws_ypixel: 432,
        };
        let pty = openpty(None, Some(&size))?;
        let mut command = Command::new(env::current_exe()?);
        command
            .args([
                "--exact",
                "core::backend::crossterm::pty_tests::discovery_and_rollback_in_a_pty",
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

    fn confirm(&mut self, mode: u8) -> io::Result<()> {
        let sent = self.through("\x1b[c")?;
        assert_eq!(sent, CONFIRM);
        write!(self.terminal, "\x1b[?1016;{mode}$y{DA1}")
    }
}

#[test]
fn discovery_and_rollback_in_a_pty() -> TestResult {
    if env::var_os(CHILD).is_some() {
        return child();
    }
    let mut peer = Peer::start()?;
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
    write!(peer.terminal, "{PITCH}{}{DA1}", itty_protocol::BASE_REPLY)?;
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
