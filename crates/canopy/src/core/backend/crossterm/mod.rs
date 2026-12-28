//! xterm terminal adapter: run options, interrupt policy, and the run
//! loop.

mod input;
mod modes;
mod output;
mod probe;
#[cfg(test)]
mod pty_tests;
mod session;

use std::{
    io::{self, Write},
    time::Duration,
};

use tokio::runtime::Builder;
#[cfg(test)]
use xterm::event as cevent;

use self::input::EventSource;
pub use self::{output::CrosstermRender, session::CrosstermControl};
use crate::{
    Canopy,
    backend::{BackendControl, TerminalSession},
    core::{Core, canopy::TurnSelector, dump::dump},
    error,
    error::Result,
    geom::Size,
    input::{Event, key},
    layout::FrameMode,
    runtime::TurnInput,
};

/// Host handling of terminal Ctrl+C input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InterruptPolicy {
    /// Restore the terminal and exit the host loop with status 130.
    #[default]
    Exit130,
    /// Deliver Ctrl+C through normal application input routing.
    RouteToApplication,
}

/// Terminal adapter policy, applied before application input dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunOptions {
    /// Policy for Ctrl+C.
    pub interrupt_policy: InterruptPolicy,
    /// Optional exact key that exits even when Ctrl+C is routed.
    pub emergency_exit: Option<key::Key>,
    /// Whether an exit on Ctrl+C or the emergency key prints the node tree to
    /// standard error after it restores the terminal.
    pub interrupt_dump: bool,
    /// Whether copies and URLs reach the desktop of the person at the terminal.
    /// Without it they go to the desktop log, as in a headless run. A host
    /// that owns the terminal, such as a test, turns it off.
    pub desktop: bool,
    /// Always use glyph borders. Skip border and mouse-mode discovery.
    pub force_glyphs: bool,
    /// Time allowed per probe batch, including confirmation and resize.
    pub probe_timeout: Duration,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            interrupt_policy: InterruptPolicy::default(),
            emergency_exit: None,
            interrupt_dump: true,
            desktop: true,
            force_glyphs: false,
            probe_timeout: Duration::from_millis(150),
        }
    }
}

/// Return whether a key is Ctrl+C.
fn is_control_c(pressed: key::Key) -> bool {
    pressed.key == key::KeyCode::Char('c') && pressed.mods.ctrl
}

/// Take the interrupts of a batch before it dispatches, and return the rest
/// of the batch and the exit status, if the host exits.
///
/// The emergency key always exits. Under `InterruptPolicy::Exit130`, the
/// application's interrupt hook takes each Ctrl+C first, and the host exits
/// on the first one that the hook declines. A taken Ctrl+C leaves the batch.
/// An exit restores the terminal before any event of the batch dispatches.
fn intercept_interrupt(
    session: &mut TerminalSession<impl BackendControl>,
    canopy: &mut Canopy,
    work: TurnInput,
    options: RunOptions,
) -> Result<(TurnInput, Option<i32>)> {
    let TurnInput::Events(events) = work else {
        return Ok((work, None));
    };
    let mut kept = Vec::with_capacity(events.len());
    for event in events {
        if let Event::Key(pressed) = event {
            let emergency = options.emergency_exit == Some(pressed);
            let interrupt =
                options.interrupt_policy == InterruptPolicy::Exit130 && is_control_c(pressed);
            if interrupt && !emergency && canopy.take_interrupt() {
                // The hook took the key, so a host that sent it sees it taken.
                canopy.count_input();
                continue;
            }
            if emergency || interrupt {
                session.suspend()?;
                return Ok((TurnInput::Events(kept), Some(130)));
            }
        }
        kept.push(event);
    }
    Ok((TurnInput::Events(kept), None))
}

/// Map IO results into canopy errors.
fn translate_result<T>(e: io::Result<T>) -> Result<T> {
    e.map_err(error::Error::TerminalIo)
}

/// Restore the terminal, then write a heading and a node tree dump to `out`.
///
/// The order matters: what a program writes before the restore goes to the
/// alternate screen, and is lost with it.
fn stop_and_dump(
    session: &mut TerminalSession<impl BackendControl>,
    core: &Core,
    heading: &str,
    out: &mut impl Write,
) -> io::Result<()> {
    if let Err(error) = session.suspend() {
        writeln!(out, "terminal restore failed: {error}")?;
    }
    writeln!(out, "{heading}")?;
    match dump(core) {
        Ok(tree) => writeln!(out, "{tree}"),
        Err(error) => writeln!(out, "Failed to dump node tree: {error}"),
    }
}

/// Handle a render error by restoring the terminal, and writing the error and
/// the node tree to `out`.
fn handle_render_error(
    error: error::Error,
    core: &Core,
    session: &mut TerminalSession<impl BackendControl>,
    out: &mut impl Write,
) -> error::Error {
    let heading = format!("Render error: {error}\n\nNode tree dump:");
    // The error of the frame counts more than a failure to report it.
    drop(stop_and_dump(session, core, &heading, out));
    error
}

/// Publish the geometry and rendering support as one session update. A
/// resize or resume invalidates the previous output even on the same grid.
fn apply_session(
    cnpy: &mut Canopy,
    backend: &mut CrosstermRender,
    session: &CrosstermControl,
) -> Result<()> {
    let host = session.frame_session(backend.color);
    cnpy.install_frame_session(host)?;
    backend.native_frames = cnpy.frame_mode() != FrameMode::Glyphs;
    backend.configure_graphics(host);
    Ok(())
}

/// Run the terminal adapter until the application requests an exit.
///
/// `options` decides how Ctrl+C and the emergency exit key stop the loop. With
/// the default options, Ctrl+C restores the terminal, dumps the node tree, and
/// returns status 130. `RunOptions::interrupt_dump` turns the dump off, and an
/// interrupt hook (`Setup::on_interrupt`) can take a Ctrl+C instead.
/// Keyboard enhancement flags are enabled so escape codes are unambiguous.
pub fn runloop(mut cnpy: Canopy, options: RunOptions) -> Result<i32> {
    let session = TerminalSession::new(Box::new(CrosstermControl::new(options)))?;
    let mut be = CrosstermRender::default();

    let rx = cnpy
        .event_rx
        .take()
        .ok_or_else(|| error::Error::Invalid("event loop already initialized".into()))?;

    let size = session.backend.grid;
    cnpy.set_screen_size(Size::new(size.0.into(), size.1.into()))?;
    apply_session(&mut cnpy, &mut be, &session.backend)?;
    let mut events = EventSource::new(session, rx);
    events.pitch = cnpy.frame_features().pitch;
    cnpy.set_motion_live(true);
    cnpy.attach_terminal();
    if options.desktop {
        cnpy.attach_desktop();
    }

    let runtime = Builder::new_current_thread()
        .enable_time()
        .build()
        .map_err(|error| error::Error::Driver(format!("cannot start event runtime: {error}")))?;
    let _runtime_context = runtime.enter();

    let mut selector = TurnSelector::default();
    // Whether the terminal is over the render limits. The application then
    // runs on at the last size that fit, and draws nothing: a frame of that
    // size can be wider or higher than the terminal is now.
    let mut oversized = false;
    // The first turn prepares the initial frame.
    let mut work = TurnInput::Prepare;
    loop {
        if let TurnInput::Events(ref batch) = work
            && let [Event::Resize(size)] = batch.as_slice()
        {
            oversized = !cnpy.fits_render_limits(*size);
            let grid = (
                u16::try_from(size.w).unwrap_or_default(),
                u16::try_from(size.h).unwrap_or_default(),
            );
            let control = &mut events.terminal.backend;
            translate_result(control.resize(grid))?;
            events.pitch = control.probe.pitch;
            // Each resize drops the output baseline, so the first frame that
            // fits again is drawn in full.
            apply_session(&mut cnpy, &mut be, control)?;
            if oversized {
                // A turn that takes this size fails, which ends the run and
                // the application with it. The event still counts as input.
                cnpy.count_input();
                work = TurnInput::Events(Vec::new());
            }
        }
        let (rest, exit) = intercept_interrupt(&mut events.terminal, &mut cnpy, work, options)?;
        work = rest;
        if let Some(code) = exit {
            drop(be.clear_graphics());
            if options.interrupt_dump {
                // The exit stands although the report of the tree fails.
                drop(stop_and_dump(
                    &mut events.terminal,
                    &cnpy.core,
                    "\nTerminal interrupt - Node tree dump:",
                    &mut io::stderr(),
                ));
            }
            return Ok(code);
        }

        let outcome = cnpy.turn(work)?;
        // Before the exit, so a command that copies and exits still copies.
        if let Some(text) = cnpy.take_terminal_copy() {
            be.write_copy(&text).map_err(error::Error::TerminalIo)?;
        }
        if let Some(code) = outcome.exit_code {
            drop(be.clear_graphics());
            return Ok(code);
        }
        if !oversized && (outcome.frame.is_some() || outcome.motion) {
            // The turn may have changed the painting preference. Keep the
            // input decoder on its actual, independently negotiated unit.
            be.native_frames = cnpy.frame_mode() != FrameMode::Glyphs;
            cnpy.emit_frame(&mut be).map_err(|error| {
                drop(be.clear_graphics());
                handle_render_error(error, &cnpy.core, &mut events.terminal, &mut io::stderr())
            })?;
        }
        // An APC string follows the frame of its turn, so a terminal that
        // reads it has read that frame.
        let apcs = cnpy.take_terminal_apcs();
        if !apcs.is_empty() {
            be.write_apcs(&apcs).map_err(error::Error::TerminalIo)?;
        }
        work = runtime.block_on(selector.next(&mut cnpy, events.next_input()))?;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use futures::{StreamExt, channel::mpsc, executor::block_on, stream};

    use super::*;
    use crate::{
        CanopyBuilder,
        input::key::Key,
        script::EvalRequest,
        testing::{backend::TestRender, contracts},
    };

    #[test]
    fn shared_trace_crosses_terminal_ingestion_driver_and_emission() -> Result<()> {
        let mut canopy = contracts::app()?;
        canopy.turn(TurnInput::Prepare)?;
        let mut backend = TestRender::new();
        canopy.emit_frame(&mut backend)?;
        let (_tx, rx) = mpsc::unbounded();
        let terminal = stream::iter([Ok(cevent::Event::Key(cevent::KeyEvent::new(
            cevent::KeyCode::Char('x'),
            cevent::KeyModifiers::empty(),
        )))]);
        let mut events = EventSource::new(terminal, rx);
        let work = block_on(TurnSelector::default().next(&mut canopy, events.next_input()))?;
        assert!(
            matches!(&work, TurnInput::Events(events) if matches!(events.as_slice(), [Event::Key(_)]))
        );
        let outcome = canopy.turn(work)?;
        assert!(outcome.frame.is_some());
        canopy.emit_frame(&mut backend)?;
        assert_eq!(
            canopy.snapshot().unwrap().nodes[0]
                .semantics
                .value
                .as_deref(),
            Some("1")
        );
        assert_eq!(
            backend.text,
            ["111111111111", "111111111111", "111111111111"]
        );

        let request = EvalRequest {
            source: contracts::SCRIPT.into(),
            timeout: None,
        };
        let mut outcome = canopy.turn(TurnInput::StartEval(request))?;
        if outcome.completed.is_empty() {
            outcome = canopy.turn(TurnInput::Wake)?;
        }
        assert_eq!(outcome.completed.len(), 1);
        assert_eq!(
            outcome.completed[0].result.as_ref().unwrap(),
            &contracts::expected()
        );
        canopy.emit_frame(&mut backend)?;
        assert_eq!(
            backend.text,
            ["999999999999", "999999999999", "999999999999"]
        );
        Ok(())
    }

    /// Backend lifecycle recorder used without acquiring a real terminal.
    #[derive(Debug)]
    struct PolicyBackend(Arc<AtomicUsize>);

    impl BackendControl for PolicyBackend {
        fn start(&mut self) -> Result<()> {
            Ok(())
        }
        fn stop(&mut self) -> Result<()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    /// Focusable terminal stand-in that records routed control keys.
    struct PolicyTerminal(Arc<AtomicUsize>);

    impl crate::Widget for PolicyTerminal {
        fn accept_focus(&self, _ctx: &dyn crate::ViewContext) -> bool {
            true
        }
        fn accepts_key(&self, _key: Key, _ctx: &dyn crate::ViewContext) -> bool {
            true
        }
        fn on_key(&mut self, _key: Key, _ctx: &mut dyn crate::Context) -> Result<()> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    /// The bytes of a terminal, shared by the session and what writes to it.
    #[derive(Clone, Debug, Default)]
    struct Transcript(Arc<Mutex<Vec<u8>>>);

    impl Write for Transcript {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl BackendControl for Transcript {
        fn start(&mut self) -> Result<()> {
            Ok(())
        }
        fn stop(&mut self) -> Result<()> {
            translate_result(self.write_all(b"[restored]"))
        }
    }

    #[test]
    fn a_render_error_is_written_after_the_terminal_restores() -> Result<()> {
        let mut out = Transcript::default();
        let mut session = TerminalSession::new(Box::new(out.clone()))?;
        let canopy = CanopyBuilder::new().build()?;
        let failure = error::Error::Invalid("no frame".into());
        let failure = handle_render_error(failure, &canopy.core, &mut session, &mut out);
        assert_eq!(failure.to_string(), "invalid: no frame");
        let written = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        assert!(
            written
                .starts_with("[restored]Render error: invalid: no frame\n\nNode tree dump:\nroot "),
            "{written}"
        );
        Ok(())
    }

    #[test]
    fn adapter_interrupt_policy_routes_or_exits_and_restores_once() -> Result<()> {
        let control_c = key::Ctrl + 'c';
        let emergency = key::Ctrl + key::Alt + 'q';
        for (policy, pressed, expected_exit) in [
            (InterruptPolicy::Exit130, control_c, Some(130)),
            (InterruptPolicy::RouteToApplication, control_c, None),
            (InterruptPolicy::RouteToApplication, emergency, Some(130)),
            (InterruptPolicy::RouteToApplication, key::Ctrl + 'q', None),
        ] {
            let stops = Arc::new(AtomicUsize::new(0));
            let received = Arc::new(AtomicUsize::new(0));
            let mut session = TerminalSession::new(Box::new(PolicyBackend(stops.clone())))?;
            let mut canopy = CanopyBuilder::new().build()?;
            canopy.replace_root(PolicyTerminal(received.clone()))?;
            canopy.set_screen_size(Size::new(8, 2))?;
            canopy.turn(TurnInput::Prepare)?;
            let work = TurnInput::Events(vec![Event::Key(pressed)]);
            let (work, result) = intercept_interrupt(
                &mut session,
                &mut canopy,
                work,
                RunOptions {
                    interrupt_policy: policy,
                    emergency_exit: Some(emergency),
                    ..RunOptions::default()
                },
            )?;
            assert_eq!(result, expected_exit);
            if result.is_none() {
                canopy.turn(work)?;
            }
            assert_eq!(
                received.load(Ordering::SeqCst),
                usize::from(expected_exit.is_none())
            );
            drop(session);
            assert_eq!(stops.load(Ordering::SeqCst), 1);
        }
        assert_eq!(
            RunOptions::default().interrupt_policy,
            InterruptPolicy::Exit130
        );
        assert!(RunOptions::default().interrupt_dump);
        Ok(())
    }

    #[test]
    fn caps_lock_changes_no_key_that_exits() -> Result<()> {
        use cevent::KeyModifiers as Held;

        for (c, held, expected_exit) in [
            // Shift raises the letter, so the chord is not Ctrl+C.
            ('c', Held::CONTROL | Held::SHIFT, None),
            ('c', Held::CONTROL, Some(130)),
            ('q', Held::CONTROL | Held::ALT, Some(130)),
        ] {
            let (_tx, rx) = mpsc::unbounded();
            let terminal = stream::iter([Ok(cevent::Event::Key(
                cevent::KeyEvent::new_with_kind_and_state(
                    cevent::KeyCode::Char(c),
                    held,
                    cevent::KeyEventKind::Press,
                    cevent::KeyEventState::CAPS_LOCK,
                ),
            ))])
            .chain(stream::pending());
            let work = block_on(EventSource::new(terminal, rx).next_input())?;
            let mut session = TerminalSession::new(Box::new(PolicyBackend(Arc::default())))?;
            let (rest, exit) = intercept_interrupt(
                &mut session,
                &mut CanopyBuilder::new().build()?,
                work,
                RunOptions {
                    emergency_exit: Some(key::Ctrl + key::Alt + 'q'),
                    ..RunOptions::default()
                },
            )?;
            assert_eq!(exit, expected_exit, "{held:?} {c}");
            assert!(
                matches!(&rest, TurnInput::Events(kept) if kept.is_empty() == exit.is_some()),
                "{held:?} {c}: a key that does not exit reaches the application"
            );
        }
        Ok(())
    }

    /// Interrupts that `take_first_interrupt` has seen.
    static OFFERED: AtomicUsize = AtomicUsize::new(0);

    /// Take the first interrupt, and decline every later one.
    fn take_first_interrupt(_context: &mut dyn crate::Context) -> Result<bool> {
        Ok(OFFERED.fetch_add(1, Ordering::SeqCst) == 0)
    }

    #[test]
    fn an_interrupt_hook_takes_ctrl_c_until_it_declines() -> Result<()> {
        let control_c = key::Ctrl + 'c';
        let emergency = key::Ctrl + key::Alt + 'q';
        let options = RunOptions {
            emergency_exit: Some(emergency),
            ..RunOptions::default()
        };
        let stops = Arc::new(AtomicUsize::new(0));
        let received = Arc::new(AtomicUsize::new(0));
        let mut session = TerminalSession::new(Box::new(PolicyBackend(stops.clone())))?;
        let mut canopy = CanopyBuilder::new()
            .configure(|setup| {
                setup.on_interrupt(take_first_interrupt);
                Ok(())
            })
            .build()?;
        canopy.replace_root(PolicyTerminal(received.clone()))?;
        canopy.set_screen_size(Size::new(8, 2))?;
        canopy.turn(TurnInput::Prepare)?;

        // The hook takes the first Ctrl+C, and the rest of the batch runs.
        let batch = TurnInput::Events(vec![Event::Key(control_c), Event::Key(key::Key::from('x'))]);
        let (rest, exit) = intercept_interrupt(&mut session, &mut canopy, batch, options)?;
        assert_eq!(exit, None);
        assert!(matches!(&rest, TurnInput::Events(events) if events.len() == 1));
        canopy.turn(rest)?;
        assert_eq!(canopy.input_count(), 2, "the taken Ctrl+C counts as input");
        assert_eq!(
            received.load(Ordering::SeqCst),
            1,
            "Ctrl+C reached no widget"
        );

        // The emergency key exits without asking the hook.
        let (_, exit) = intercept_interrupt(
            &mut session,
            &mut canopy,
            TurnInput::Events(vec![Event::Key(emergency)]),
            options,
        )?;
        assert_eq!(exit, Some(130));
        assert_eq!(OFFERED.load(Ordering::SeqCst), 1);

        // A declined Ctrl+C exits.
        let (_, exit) = intercept_interrupt(
            &mut session,
            &mut canopy,
            TurnInput::Events(vec![Event::Key(control_c)]),
            options,
        )?;
        assert_eq!(exit, Some(130));
        assert_eq!(OFFERED.load(Ordering::SeqCst), 2);
        drop(session);
        assert_eq!(
            stops.load(Ordering::SeqCst),
            1,
            "the terminal restores once"
        );
        Ok(())
    }
}
