//! Negotiate a single mouse encoding. Tracking always starts last and stops
//! first. Initial DECRPM values survive resize and confirmation probes.

use std::{io, time::Duration};

use itty_protocol::MouseUnit;
use xterm::event::session::{Input, Probe};

use super::{
    probe::{MouseModes, ProbeResult},
    session::{TerminalOperations, record_release},
};

/// The decoder side of a mode change. Tests can fail confirmation without
/// involving a tty or a timer.
pub(super) trait MouseInput {
    /// Check for a fresh set report before DA1, after selecting 1016.
    fn confirm_pixels(&mut self, timeout: Duration) -> io::Result<bool>;
    /// Set the decoder before accepting reports.
    fn enable(&mut self, unit: MouseUnit);
}

impl MouseInput for Input {
    fn confirm_pixels(&mut self, timeout: Duration) -> io::Result<bool> {
        let reply = self.probe(
            &mut io::stderr(),
            Probe {
                pixels: true,
                ..Probe::default()
            },
            timeout,
        )?;
        Ok(reply.da1 && reply.pixels == Some(1))
    }

    fn enable(&mut self, unit: MouseUnit) {
        self.set_mouse_unit(unit);
        self.discard_mouse(false);
    }
}

/// Successful mouse acquisitions that must be undone on exit or suspend.
#[derive(Debug, Default)]
pub(super) struct MouseState {
    /// Original mode bits, never the reply to a subsequent confirmation.
    pub(super) initial: MouseModes,
    /// Stock capture, for terminals without DECRQM.
    legacy: bool,
    /// Separate tracking for negotiated encodings.
    tracking: bool,
    /// A successful encoding change requires restoring SGR state.
    restore_sgr: bool,
    /// The session has selected pixels from reset and must turn them off.
    clear_pixels: bool,
    /// Restore an originally selected pixel encoding last.
    reselect_pixels: bool,
    /// Current decoder unit, including fixed pixels without confirmation.
    pub(super) unit: Option<MouseUnit>,
    /// Whether a fresh confirmation succeeded, absent if not attempted.
    pub(super) confirmed: Option<bool>,
}

impl MouseState {
    /// Whether we have any acquisition left to release.
    pub(super) fn active(&self) -> bool {
        self.legacy
            || self.tracking
            || self.restore_sgr
            || self.clear_pixels
            || self.reselect_pixels
    }

    /// Select a changeable encoding, recording its inverse before the next
    /// fallible operation. Selecting or resetting either bit may affect both.
    fn encode(
        &mut self,
        terminal: &mut impl TerminalOperations,
        unit: MouseUnit,
        set: bool,
    ) -> io::Result<()> {
        terminal.encoding(unit, set)?;
        self.restore_sgr = true;
        self.reselect_pixels = self.initial.pixels == Some(1);
        if unit == MouseUnit::Pixels {
            self.clear_pixels = set && !self.reselect_pixels;
        }
        Ok(())
    }

    /// Select the reporting unit and then start tracking. Unchangeable pixel
    /// input is usable for ordinary cell routing only with a measured pitch.
    pub(super) fn activate(
        &mut self,
        terminal: &mut impl TerminalOperations,
        reader: &mut impl MouseInput,
        probe: ProbeResult,
        timeout: Duration,
    ) -> io::Result<()> {
        self.confirmed = None;
        self.unit = None;
        let mut unit = MouseUnit::Cells;
        let change_sgr = matches!(self.initial.sgr, Some(1 | 2));
        let change_pixels = matches!(self.initial.pixels, Some(1 | 2));
        if self.initial.pixels == Some(3) || (self.initial.pixels == Some(1) && !change_sgr) {
            if !probe.complete || probe.pitch.is_none() {
                return Ok(());
            }
            unit = MouseUnit::Pixels;
        } else if change_sgr {
            if change_pixels && probe.native_frames() {
                self.encode(terminal, MouseUnit::Cells, true)?;
                self.encode(terminal, MouseUnit::Pixels, true)?;
                self.confirmed = Some(reader.confirm_pixels(timeout)?);
            }
            if self.confirmed == Some(true) {
                unit = MouseUnit::Pixels;
            } else {
                if change_pixels {
                    self.encode(terminal, MouseUnit::Pixels, false)?;
                }
                self.encode(terminal, MouseUnit::Cells, true)?;
            }
        } else if self.initial.sgr != Some(3) {
            reader.enable(unit);
            terminal.enable_mouse_capture()?;
            self.legacy = true;
            self.unit = Some(unit);
            return Ok(());
        }
        reader.enable(unit);
        terminal.tracking(true)?;
        self.tracking = true;
        self.unit = Some(unit);
        Ok(())
    }

    /// Pause reporting without losing the initial encoding for rollback.
    pub(super) fn pause(&mut self, terminal: &mut impl TerminalOperations) -> io::Result<()> {
        if self.tracking {
            terminal.tracking(false)?;
            self.tracking = false;
        }
        if self.legacy {
            terminal.disable_mouse_capture()?;
            self.legacy = false;
        }
        self.confirmed = None;
        self.unit = None;
        Ok(())
    }

    /// Restore SGR last but one: either encoding's reset can deselect the
    /// other one, and a terminal may initially report both modes set.
    pub(super) fn release(&mut self, terminal: &mut impl TerminalOperations) -> io::Result<()> {
        let mut first = self.pause(terminal).err();
        if self.clear_pixels {
            record_release(
                terminal.encoding(MouseUnit::Pixels, false),
                &mut self.clear_pixels,
                &mut first,
            );
        }
        if self.restore_sgr {
            record_release(
                terminal.encoding(MouseUnit::Cells, self.initial.sgr == Some(1)),
                &mut self.restore_sgr,
                &mut first,
            );
        }
        if self.reselect_pixels {
            record_release(
                terminal.encoding(MouseUnit::Pixels, true),
                &mut self.reselect_pixels,
                &mut first,
            );
        }
        // A retry of an earlier encoding transition may invalidate the
        // later ones. Keep the rest of that sequence pending as well.
        self.restore_sgr |= self.clear_pixels;
        self.reselect_pixels |= self.restore_sgr && self.initial.pixels == Some(1);
        first.map_or(Ok(()), Err)
    }
}
