//! Terminal session: acquire and release terminal capabilities.

use std::{
    io::{self, Stderr},
    pin::Pin,
    task::{Context, Poll},
};

use futures::Stream;
use itty_protocol::MouseUnit;
use xterm::{
    ExecutableCommand, cursor as ccursor, event as cevent,
    event::session::{Input, InputEvent, MouseEncoding, MouseTracking, Probe},
    terminal,
};

use super::{
    RunOptions,
    modes::MouseState,
    probe::{self, ProbeResult},
    translate_result,
};
use crate::{
    backend::{BackendControl, TerminalSession},
    error::Result,
    layout::FrameMode,
    runtime::{FrameFallback, FrameMouse, FramePreference, FrameProbe, FrameSession, ProbeSource},
};

/// Terminal operations needed to acquire and restore a session.
pub(super) trait TerminalOperations {
    /// Toggle pointer reports without touching their units.
    fn tracking(&mut self, enabled: bool) -> io::Result<()>;
    /// Change only one encoding.
    fn encoding(&mut self, unit: MouseUnit, enabled: bool) -> io::Result<()>;
    /// Enable terminal raw mode.
    fn enable_raw_mode(&mut self) -> io::Result<()>;
    /// Disable terminal raw mode.
    fn disable_raw_mode(&mut self) -> io::Result<()>;
    /// Enter the alternate screen.
    fn enter_alternate_screen(&mut self) -> io::Result<()>;
    /// Leave the alternate screen.
    fn leave_alternate_screen(&mut self) -> io::Result<()>;
    /// Enable mouse capture.
    fn enable_mouse_capture(&mut self) -> io::Result<()>;
    /// Disable mouse capture.
    fn disable_mouse_capture(&mut self) -> io::Result<()>;
    /// Hide the cursor.
    fn hide_cursor(&mut self) -> io::Result<()>;
    /// Show the cursor.
    fn show_cursor(&mut self) -> io::Result<()>;
    /// Push keyboard enhancement flags.
    fn push_keyboard_enhancements(&mut self) -> io::Result<()>;
    /// Pop keyboard enhancement flags.
    fn pop_keyboard_enhancements(&mut self) -> io::Result<()>;
    /// Enable terminal focus change reporting.
    fn enable_focus_change(&mut self) -> io::Result<()>;
    /// Disable terminal focus change reporting.
    fn disable_focus_change(&mut self) -> io::Result<()>;
    /// Enable bracketed paste.
    fn enable_bracketed_paste(&mut self) -> io::Result<()>;
    /// Disable bracketed paste.
    fn disable_bracketed_paste(&mut self) -> io::Result<()>;
}

impl TerminalOperations for Stderr {
    fn tracking(&mut self, enabled: bool) -> io::Result<()> {
        self.execute(MouseTracking(enabled)).map(drop)
    }
    fn encoding(&mut self, unit: MouseUnit, enabled: bool) -> io::Result<()> {
        self.execute(MouseEncoding(unit, enabled)).map(drop)
    }
    fn enable_raw_mode(&mut self) -> io::Result<()> {
        terminal::enable_raw_mode()
    }

    fn disable_raw_mode(&mut self) -> io::Result<()> {
        terminal::disable_raw_mode()
    }

    fn enter_alternate_screen(&mut self) -> io::Result<()> {
        self.execute(terminal::EnterAlternateScreen).map(|_| ())
    }

    fn leave_alternate_screen(&mut self) -> io::Result<()> {
        self.execute(terminal::LeaveAlternateScreen).map(|_| ())
    }

    fn enable_mouse_capture(&mut self) -> io::Result<()> {
        self.execute(cevent::EnableMouseCapture).map(|_| ())
    }

    fn disable_mouse_capture(&mut self) -> io::Result<()> {
        self.execute(cevent::DisableMouseCapture).map(|_| ())
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.execute(ccursor::Hide).map(|_| ())
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.execute(ccursor::Show).map(|_| ())
    }

    /// Ask a kitty keyboard protocol terminal to report every key as an escape
    /// code. A key that types text then keeps its modifiers, so shift+space
    /// differs from space. The shifted alternate gives the character a shifted
    /// key types, which the base key alone does not say.
    fn push_keyboard_enhancements(&mut self) -> io::Result<()> {
        self.execute(cevent::PushKeyboardEnhancementFlags(
            cevent::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                | cevent::KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                | cevent::KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES,
        ))
        .map(|_| ())
    }

    fn pop_keyboard_enhancements(&mut self) -> io::Result<()> {
        self.execute(cevent::PopKeyboardEnhancementFlags)
            .map(|_| ())
    }

    fn enable_focus_change(&mut self) -> io::Result<()> {
        self.execute(cevent::EnableFocusChange).map(|_| ())
    }

    fn disable_focus_change(&mut self) -> io::Result<()> {
        self.execute(cevent::DisableFocusChange).map(|_| ())
    }

    /// Ask the terminal to send a paste as one text. Without this, a paste
    /// arrives as keys, and its line breaks act as Enter.
    fn enable_bracketed_paste(&mut self) -> io::Result<()> {
        self.execute(cevent::EnableBracketedPaste).map(|_| ())
    }

    fn disable_bracketed_paste(&mut self) -> io::Result<()> {
        self.execute(cevent::DisableBracketedPaste).map(|_| ())
    }
}

/// Terminal capabilities currently owned by one controller.
#[derive(Debug, Default)]
struct TerminalCapabilities {
    /// Whether raw mode is active.
    raw_mode_enabled: bool,
    /// Whether the alternate screen is active.
    alternate_screen_entered: bool,
    /// Negotiated tracking and the encoding to restore.
    mouse: MouseState,
    /// Whether the cursor is hidden.
    cursor_hidden: bool,
    /// Whether keyboard enhancement flags were pushed.
    keyboard_enhancements_pushed: bool,
    /// Whether focus change reporting is enabled.
    focus_change_enabled: bool,
    /// Whether bracketed paste is enabled.
    bracketed_paste_enabled: bool,
}

impl TerminalCapabilities {
    /// Return whether any terminal capability remains acquired.
    fn is_active(&self) -> bool {
        self.raw_mode_enabled
            || self.alternate_screen_entered
            || self.mouse.active()
            || self.cursor_hidden
            || self.keyboard_enhancements_pushed
            || self.focus_change_enabled
            || self.bracketed_paste_enabled
    }
}

/// Acquire terminal capabilities in dependency order.
fn acquire_terminal(
    terminal: &mut impl TerminalOperations,
    capabilities: &mut TerminalCapabilities,
) -> io::Result<()> {
    terminal.enable_raw_mode()?;
    capabilities.raw_mode_enabled = true;
    terminal.enter_alternate_screen()?;
    capabilities.alternate_screen_entered = true;
    terminal.hide_cursor()?;
    capabilities.cursor_hidden = true;
    terminal.push_keyboard_enhancements()?;
    capabilities.keyboard_enhancements_pushed = true;
    terminal.enable_focus_change()?;
    capabilities.focus_change_enabled = true;
    terminal.enable_bracketed_paste()?;
    capabilities.bracketed_paste_enabled = true;
    Ok(())
}

/// Record a capability-release result while retaining the first error.
pub(super) fn record_release(
    result: io::Result<()>,
    active: &mut bool,
    first_error: &mut Option<io::Error>,
) {
    match result {
        Ok(()) => *active = false,
        Err(error) if first_error.is_none() => *first_error = Some(error),
        Err(_) => {}
    }
}

/// Release every acquired terminal capability in reverse order.
fn release_terminal(
    terminal: &mut impl TerminalOperations,
    capabilities: &mut TerminalCapabilities,
    input: Option<&mut Input>,
) -> io::Result<()> {
    let mut first_error = capabilities.mouse.release(terminal).err();
    if let Some(input) = input {
        let result = input.suspend();
        if first_error.is_none() {
            first_error = result.err();
        }
    }
    if capabilities.bracketed_paste_enabled {
        record_release(
            terminal.disable_bracketed_paste(),
            &mut capabilities.bracketed_paste_enabled,
            &mut first_error,
        );
    }
    if capabilities.focus_change_enabled {
        record_release(
            terminal.disable_focus_change(),
            &mut capabilities.focus_change_enabled,
            &mut first_error,
        );
    }
    if capabilities.keyboard_enhancements_pushed {
        record_release(
            terminal.pop_keyboard_enhancements(),
            &mut capabilities.keyboard_enhancements_pushed,
            &mut first_error,
        );
    }
    if capabilities.cursor_hidden {
        record_release(
            terminal.show_cursor(),
            &mut capabilities.cursor_hidden,
            &mut first_error,
        );
    }
    if capabilities.alternate_screen_entered {
        record_release(
            terminal.leave_alternate_screen(),
            &mut capabilities.alternate_screen_entered,
            &mut first_error,
        );
    }
    if capabilities.raw_mode_enabled {
        record_release(
            terminal.disable_raw_mode(),
            &mut capabilities.raw_mode_enabled,
            &mut first_error,
        );
    }
    first_error.map_or(Ok(()), Err)
}

/// A single reader persists through startup, resize, suspend and resume.
pub struct CrosstermControl {
    /// Stderr handle used for terminal operations.
    terminal: Stderr,
    /// Capabilities currently owned by the controller.
    capabilities: TerminalCapabilities,
    /// Reader installed after acquiring raw mode.
    input: Option<Input>,
    /// User policy for every discovery transaction.
    pub(super) options: RunOptions,
    /// Current pitch, graphics and border capabilities.
    pub(super) probe: ProbeResult,
    /// The most recent discovery transaction.
    source: FrameProbe,
    /// Grid against which the pitch was measured.
    pub(super) grid: (u16, u16),
}

impl CrosstermControl {
    /// A new controller has no reader and owns no modes.
    pub(super) fn new(options: RunOptions) -> Self {
        Self {
            terminal: io::stderr(),
            capabilities: TerminalCapabilities::default(),
            input: None,
            options,
            probe: ProbeResult::default(),
            source: FrameProbe::Activation,
            grid: (0, 0),
        }
    }

    /// Activate a newly acquired terminal. No mouse command precedes the
    /// first reply batch. On resume preserve typed keys and partial sequences.
    fn activate(&mut self) -> io::Result<()> {
        let input = match &mut self.input {
            Some(input) => {
                input.resume()?;
                self.source = FrameProbe::Resume;
                input
            }
            None => self.input.insert(Input::new()?),
        };
        input.discard_mouse(true);
        self.grid = terminal::size()?;
        self.probe = probe::probe_terminal(input, self.grid, self.options)?;
        self.capabilities.mouse.initial = self.probe.modes;
        self.capabilities.mouse.activate(
            &mut self.terminal,
            input,
            self.probe,
            self.options.probe_timeout,
        )
    }

    /// Retire stale mouse reports and negotiate again before routing against
    /// the new layout. Recheck the host and pitch in one DA1 batch.
    pub(super) fn resize(&mut self, grid: (u16, u16)) -> io::Result<()> {
        let input = self
            .input
            .as_mut()
            .ok_or_else(|| io::Error::other("terminal reader not installed"))?;
        let mouse = &mut self.capabilities.mouse;
        mouse.pause(&mut self.terminal)?;
        input.discard_mouse(true);
        let replies = input.probe(
            &mut self.terminal,
            Probe {
                cells: true,
                borders: !self.options.force_glyphs,
                ..Probe::default()
            },
            self.options.probe_timeout,
        )?;
        self.grid = grid;
        self.source = FrameProbe::Resize;
        self.probe
            .refresh(grid, terminal::window_size().ok(), &replies);
        mouse.activate(
            &mut self.terminal,
            input,
            self.probe,
            self.options.probe_timeout,
        )
    }

    /// Precise scrollbar hit targets require a fresh confirmation.
    pub(super) fn precise(&self) -> bool {
        self.capabilities.mouse.confirmed == Some(true)
    }

    /// Automatic policy before any temporary application preference. Resize
    /// keeps the original mode reports for restoration but selects the input
    /// unit again, including a fresh pixel confirmation when possible.
    pub(super) fn frame_session(&self, color: bool) -> FrameSession {
        let probe = self.probe;
        let forced_glyphs = self.options.force_glyphs;
        let fallback = if forced_glyphs {
            Some(FrameFallback::Startup)
        } else {
            probe.fallback()
        };
        let mode = if fallback.is_some() {
            FrameMode::Glyphs
        } else if self.precise() {
            FrameMode::Precise
        } else {
            FrameMode::Gutters
        };
        let source = |queried: bool, refresh: bool| {
            if !queried {
                ProbeSource::Unprobed
            } else if self.source == FrameProbe::Resize && !refresh {
                ProbeSource::Retained
            } else {
                ProbeSource::Fresh
            }
        };
        let mouse = &self.capabilities.mouse;
        FrameSession {
            mode,
            headless: false,
            preference: FramePreference::Auto,
            forced_glyphs,
            fallback,
            pitch: probe.pitch,
            pitch_source: probe.pitch_source,
            probe: self.source,
            complete: Some(probe.complete),
            borders_probe: source(!forced_glyphs, true),
            mouse_probe: source(!forced_glyphs, false),
            graphics_probe: source(color, false),
            features: probe.features,
            mouse: match mouse.unit {
                Some(MouseUnit::Cells) => FrameMouse::Cells,
                Some(MouseUnit::Pixels) => FrameMouse::Pixels,
                None => FrameMouse::Disabled,
            },
            sgr: probe.modes.sgr,
            pixels: probe.modes.pixels,
            pixel_confirmed: mouse.confirmed,
            color,
            graphics: probe.capabilities,
            kitty_local_temp_file: probe.kitty_local_temp_file,
            kitty_shared_memory: probe.kitty_shared_memory,
        }
    }

    /// Finish all release steps even when an earlier one fails.
    fn exit(&mut self) -> io::Result<()> {
        release_terminal(
            &mut self.terminal,
            &mut self.capabilities,
            self.input.as_mut(),
        )
    }
}

impl BackendControl for CrosstermControl {
    fn start(&mut self) -> Result<()> {
        if self.capabilities.is_active() {
            return translate_result(Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "terminal backend is already active",
            )));
        }
        let result = acquire_terminal(&mut self.terminal, &mut self.capabilities)
            .and_then(|()| self.activate());
        if result.is_err() {
            drop(self.exit());
        }
        translate_result(result)
    }

    fn stop(&mut self) -> Result<()> {
        translate_result(self.exit())
    }
}

impl Stream for TerminalSession<CrosstermControl> {
    type Item = io::Result<InputEvent>;
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match &mut self.get_mut().backend.input {
            Some(input) => Pin::new(input).poll_next(cx),
            None => Poll::Ready(None),
        }
    }
}

impl Drop for CrosstermControl {
    fn drop(&mut self) {
        drop(self.exit());
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Confirmation supplied by the test peer.
    struct FakeInput(bool);

    impl super::super::modes::MouseInput for FakeInput {
        fn confirm_pixels(&mut self, _: Duration) -> io::Result<bool> {
            Ok(self.0)
        }
        fn enable(&mut self, _: MouseUnit) {}
    }

    /// Fault-injecting terminal used to verify acquisition rollback.
    #[derive(Debug, Default)]
    struct FakeTerminal {
        calls: Vec<&'static str>,
        fail_at: Option<usize>,
        acquisitions: usize,
    }

    impl FakeTerminal {
        /// Record an acquisition and fail at the configured step.
        fn acquire(&mut self, name: &'static str) -> io::Result<()> {
            self.calls.push(name);
            self.acquisitions += 1;
            if self.fail_at == Some(self.acquisitions) {
                return Err(io::Error::other("injected terminal failure"));
            }
            Ok(())
        }

        /// Record an infallible release.
        fn release(&mut self, name: &'static str) -> io::Result<()> {
            self.calls.push(name);
            Ok(())
        }
    }

    impl TerminalOperations for FakeTerminal {
        fn tracking(&mut self, enabled: bool) -> io::Result<()> {
            self.acquire(if enabled { "tracking+" } else { "tracking-" })
        }

        fn encoding(&mut self, unit: MouseUnit, enabled: bool) -> io::Result<()> {
            self.acquire(match (unit, enabled) {
                (MouseUnit::Cells, true) => "1006+",
                (MouseUnit::Cells, false) => "1006-",
                (MouseUnit::Pixels, true) => "1016+",
                (MouseUnit::Pixels, false) => "1016-",
            })
        }
        fn enable_raw_mode(&mut self) -> io::Result<()> {
            self.acquire("raw+")
        }

        fn disable_raw_mode(&mut self) -> io::Result<()> {
            self.release("raw-")
        }

        fn enter_alternate_screen(&mut self) -> io::Result<()> {
            self.acquire("screen+")
        }

        fn leave_alternate_screen(&mut self) -> io::Result<()> {
            self.release("screen-")
        }

        fn enable_mouse_capture(&mut self) -> io::Result<()> {
            self.acquire("mouse+")
        }

        fn disable_mouse_capture(&mut self) -> io::Result<()> {
            self.release("mouse-")
        }

        fn hide_cursor(&mut self) -> io::Result<()> {
            self.acquire("cursor-")
        }

        fn show_cursor(&mut self) -> io::Result<()> {
            self.release("cursor+")
        }

        fn push_keyboard_enhancements(&mut self) -> io::Result<()> {
            self.acquire("keyboard+")
        }

        fn pop_keyboard_enhancements(&mut self) -> io::Result<()> {
            self.release("keyboard-")
        }

        fn enable_focus_change(&mut self) -> io::Result<()> {
            self.acquire("focus+")
        }

        fn disable_focus_change(&mut self) -> io::Result<()> {
            self.release("focus-")
        }

        fn enable_bracketed_paste(&mut self) -> io::Result<()> {
            self.acquire("paste+")
        }

        fn disable_bracketed_paste(&mut self) -> io::Result<()> {
            self.release("paste-")
        }
    }

    #[test]
    fn terminal_capabilities_balance_in_reverse_order() -> io::Result<()> {
        let mut terminal = FakeTerminal::default();
        let mut capabilities = TerminalCapabilities::default();

        acquire_terminal(&mut terminal, &mut capabilities)?;
        capabilities.mouse.activate(
            &mut terminal,
            &mut FakeInput(false),
            ProbeResult::default(),
            Duration::ZERO,
        )?;
        release_terminal(&mut terminal, &mut capabilities, None)?;

        assert_eq!(
            terminal.calls,
            [
                "raw+",
                "screen+",
                "cursor-",
                "keyboard+",
                "focus+",
                "paste+",
                "mouse+",
                "mouse-",
                "paste-",
                "focus-",
                "keyboard-",
                "cursor+",
                "screen-",
                "raw-",
            ]
        );
        assert!(!capabilities.is_active());
        Ok(())
    }

    #[test]
    fn every_partial_terminal_start_restores_acquired_capabilities() {
        for fail_at in 1..=7 {
            let mut terminal = FakeTerminal {
                fail_at: Some(fail_at),
                ..FakeTerminal::default()
            };
            let mut capabilities = TerminalCapabilities::default();

            acquire_terminal(&mut terminal, &mut capabilities)
                .and_then(|()| {
                    capabilities.mouse.activate(
                        &mut terminal,
                        &mut FakeInput(false),
                        ProbeResult::default(),
                        Duration::ZERO,
                    )
                })
                .expect_err("configured acquisition should fail");
            release_terminal(&mut terminal, &mut capabilities, None)
                .expect("rollback should release every acquired capability");

            assert!(!capabilities.is_active(), "failed at step {fail_at}");
        }
    }

    /// Negotiable cell and pixel reporting with an exact cell pitch.
    fn adaptive(sgr: u8, pixels: u8) -> ProbeResult {
        ProbeResult {
            features: Some(itty_protocol::Features::ALL),
            pitch: Some((9, 18)),
            complete: true,
            modes: probe::MouseModes {
                sgr: Some(sgr),
                pixels: Some(pixels),
            },
            ..ProbeResult::default()
        }
    }

    #[test]
    fn all_initial_mode_pairs_restore_in_order_after_confirmation_or_fallback() -> io::Result<()> {
        for sgr in [1, 2] {
            for pixels in [1, 2] {
                for confirm in [false, true] {
                    let mut terminal = FakeTerminal::default();
                    let probe = adaptive(sgr, pixels);
                    let mut capabilities = TerminalCapabilities::default();
                    capabilities.mouse.initial = probe.modes;
                    capabilities.mouse.activate(
                        &mut terminal,
                        &mut FakeInput(confirm),
                        probe,
                        Duration::ZERO,
                    )?;
                    assert_eq!(capabilities.mouse.confirmed, Some(confirm));
                    assert_eq!(
                        capabilities.mouse.unit,
                        Some(if confirm {
                            MouseUnit::Pixels
                        } else {
                            MouseUnit::Cells
                        })
                    );
                    release_terminal(&mut terminal, &mut capabilities, None)?;
                    let mut expected = vec!["1006+", "1016+"];
                    if !confirm {
                        expected.extend(["1016-", "1006+"]);
                    }
                    expected.extend(["tracking+", "tracking-"]);
                    if pixels == 2 && confirm {
                        expected.push("1016-");
                    }
                    expected.push(if sgr == 1 { "1006+" } else { "1006-" });
                    if pixels == 1 {
                        expected.push("1016+");
                    }
                    assert_eq!(terminal.calls, expected);
                    assert!(!capabilities.is_active());
                }
            }
        }
        Ok(())
    }

    #[test]
    fn rollback_after_every_negotiated_acquisition() -> io::Result<()> {
        for confirm in [false, true] {
            let probe = adaptive(2, 2);
            let last_step = if confirm { 9 } else { 11 };
            for step in 1..=last_step {
                let mut terminal = FakeTerminal {
                    fail_at: Some(step),
                    ..FakeTerminal::default()
                };
                let mut caps = TerminalCapabilities::default();
                caps.mouse.initial = probe.modes;
                acquire_terminal(&mut terminal, &mut caps)
                    .and_then(|()| {
                        caps.mouse.activate(
                            &mut terminal,
                            &mut FakeInput(confirm),
                            probe,
                            Duration::ZERO,
                        )
                    })
                    .expect_err("acquisition should fail");
                release_terminal(&mut terminal, &mut caps, None)?;
                assert!(!caps.is_active(), "step {step}");
                if step > 7 {
                    assert!(terminal.calls.contains(&"1006-"));
                }
                if step > 8 {
                    assert!(terminal.calls.contains(&"1016-"));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn permanent_pixel_input_with_unknown_pitch_keeps_tracking_off() -> io::Result<()> {
        let mut terminal = FakeTerminal::default();
        let mut probe = adaptive(2, 3);
        probe.pitch = None;
        let mut caps = TerminalCapabilities::default();
        caps.mouse.initial = probe.modes;
        caps.mouse
            .activate(&mut terminal, &mut FakeInput(true), probe, Duration::ZERO)?;
        assert!(terminal.calls.is_empty());
        assert_eq!(caps.mouse.confirmed, None);
        assert_eq!(caps.mouse.unit, None);
        Ok(())
    }

    #[test]
    fn resize_reports_fixed_pixels_and_retained_graphics_separately() -> io::Result<()> {
        let mut terminal = FakeTerminal::default();
        let mut host = CrosstermControl::new(RunOptions::default());
        host.probe = adaptive(2, 3);
        host.probe.capabilities.kitty_placeholders = true;
        host.probe.kitty_local_temp_file = true;
        host.source = FrameProbe::Resize;
        let mouse = &mut host.capabilities.mouse;
        mouse.initial = host.probe.modes;
        mouse.activate(
            &mut terminal,
            &mut FakeInput(false),
            host.probe,
            Duration::ZERO,
        )?;
        let session = host.frame_session(true);
        host.capabilities.mouse.release(&mut terminal)?;
        assert_eq!(session.mode, FrameMode::Gutters);
        assert_eq!(session.mouse, FrameMouse::Pixels);
        assert_eq!(session.pixel_confirmed, None);
        assert_eq!(session.graphics_probe, ProbeSource::Retained);
        assert!(session.graphics.kitty_placeholders);
        assert!(session.kitty_local_temp_file);
        Ok(())
    }
}
