use std::{
    mem,
    path::PathBuf,
    result::Result as StdResult,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use canopy::{
    Context, EventOutcome, NodeId, ViewContext, Widget,
    commands::Callback,
    error::{Error, Result},
    geom,
    geom::Size,
    input,
    input::{key, mouse},
    layout::{CanvasContext, MeasureConstraints, Measurement},
    render::{
        Render,
        cursor::{self, CursorRequest},
    },
    rgb,
    runtime::{NodeWakeHandle, NoticePost, PollLifetime},
    style::{AttrSet, Color, ResolvedStyle, Style},
    text,
};
use itty_core::{
    HostCapabilities, SelectionSnapshot, SelectionSpec, Session,
    backend::event_loop::RepaintNotifier,
    clipboard::ClipboardHandler,
    config::{EguiTTYConfig, EguiTTYConfigBuilder, Hex, PaletteConfig, PaletteKind, PaletteMeta},
    inspect::{StyledRunPublic, TerminalState},
    key::{Key as IttyKey, KeyCode as IttyKeyCode, Modifiers as IttyModifiers},
};

use crate::click::ClickTracker;

/// Fallback terminal column count before sizing is known.
const DEFAULT_COLUMNS: usize = 80;
/// Fallback terminal line count before sizing is known.
const DEFAULT_LINES: usize = 24;
/// Default scrollback history length.
const DEFAULT_SCROLLBACK: usize = 10_000;
/// Poll interval for draining PTY output.
const POLL_INTERVAL_MS: u64 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// Terminal grid sizing metadata.
struct TerminalSize {
    /// Visible terminal columns.
    columns: usize,
    /// Visible terminal rows.
    rows: usize,
}

impl TerminalSize {
    /// Convert a Canopy expanse into a terminal grid size.
    fn from_expanse(expanse: geom::Size) -> Self {
        Self {
            columns: expanse.w.max(1) as usize,
            rows: expanse.h.max(1) as usize,
        }
    }
}

/// Default terminal background color.
const DEFAULT_BACKGROUND: Color = rgb!("#000000");

/// Build the default terminal color palette.
fn default_palette() -> PaletteConfig {
    PaletteConfig {
        normal: [
            canopy_hex(rgb!("#000000")),
            canopy_hex(rgb!("#cc0000")),
            canopy_hex(rgb!("#4e9a06")),
            canopy_hex(rgb!("#c4a000")),
            canopy_hex(rgb!("#3465a4")),
            canopy_hex(rgb!("#75507b")),
            canopy_hex(rgb!("#06989a")),
            canopy_hex(rgb!("#d3d7cf")),
        ],
        bright: [
            canopy_hex(rgb!("#555753")),
            canopy_hex(rgb!("#ef2929")),
            canopy_hex(rgb!("#8ae234")),
            canopy_hex(rgb!("#fce94f")),
            canopy_hex(rgb!("#729fcf")),
            canopy_hex(rgb!("#ad7fa8")),
            canopy_hex(rgb!("#34e2e2")),
            canopy_hex(rgb!("#eeeeec")),
        ],
        dim: None,
        foreground: canopy_hex(rgb!("#eeeeec")),
        background: canopy_hex(DEFAULT_BACKGROUND),
        cursor: canopy_hex(rgb!("#ffffff")),
        bright_foreground: None,
        dim_foreground: None,
        selection_bg: None,
        selection_fg: None,
        search_match_bg: None,
        search_current_bg: None,
        meta: PaletteMeta {
            name: "canopy".to_string(),
            kind: PaletteKind::Dark,
        },
    }
}

/// Terminal widget configuration.
#[derive(Default)]
pub struct TerminalConfig {
    /// Optional command argv to run instead of the default shell.
    command: Option<Vec<String>>,
    /// Working directory for the terminal process.
    cwd: Option<PathBuf>,
    /// Variables set in the terminal process's environment, over those it
    /// inherits.
    env: Vec<(String, String)>,
    /// Takes the terminal's node, once, when the process exits.
    on_exit: Option<Callback<NodeId>>,
}

impl TerminalConfig {
    /// Construct a default terminal configuration.
    pub fn new() -> Self {
        Self::default()
    }

    /// Configure the command argv to run instead of the default shell.
    #[must_use]
    pub fn with_program<I, S>(mut self, command: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.command = Some(command.into_iter().map(Into::into).collect());
        self
    }

    /// Configure the working directory for the terminal process.
    #[must_use]
    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    /// Set the variable `key` to `value` in the terminal process's
    /// environment, over the value it inherits. A later setting of the same
    /// key wins.
    #[must_use]
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }

    /// Post the terminal's node to `callback`, once, when the process exits.
    ///
    /// The terminal already watches its process, so a host learns of the exit
    /// here rather than by polling [`Terminal::exited`]. The terminal posts the
    /// call with `Context::post`, so it runs once the terminal's poll has
    /// returned, and the host may remove the terminal.
    #[must_use]
    pub fn with_on_exit(mut self, callback: Callback<NodeId>) -> Self {
        self.on_exit = Some(callback);
        self
    }
}

/// What the session's output wakes the terminal with.
#[derive(Default)]
struct Wake {
    /// The wake handle of the current mount.
    handle: Option<NodeWakeHandle>,
    /// Whether output wakes the terminal: once it stops polling, after it
    /// reports the exit. A running terminal's poll draws its output.
    armed: bool,
}

/// The wake of a terminal, shared with its session's event loop.
///
/// The slot outlives a mount, and each mount puts its own handle in it.
#[derive(Clone, Default)]
struct WakeSlot(Arc<Mutex<Wake>>);

impl WakeSlot {
    /// Change the wake under its lock.
    fn update(&self, change: impl FnOnce(&mut Wake)) {
        change(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

impl RepaintNotifier for WakeSlot {
    fn request_repaint(&self) {
        let wake = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if wake.armed
            && let Some(handle) = &wake.handle
        {
            // An expired handle means that the terminal left the tree, and
            // its next mount puts a new one in the slot.
            let _outcome = handle.wake();
        }
    }

    fn request_repaint_after(&self, _after: Duration) {
        self.request_repaint();
    }
}

/// The text that the process last copied with OSC 52, until the terminal's
/// poll takes it. A clipboard holds one value, so the last text wins.
#[derive(Clone, Default)]
struct CopySlot(Arc<Mutex<Option<String>>>);

impl CopySlot {
    /// Take the text that waits.
    fn take(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

impl ClipboardHandler for CopySlot {
    fn set_text(&self, text: &str) -> StdResult<(), String> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(text.to_owned());
        Ok(())
    }

    fn get_text(&self) -> StdResult<String, String> {
        Err("a program in the terminal cannot read the clipboard".into())
    }
}

/// The life of a terminal's process.
enum Life {
    /// The terminal has not mounted, so it has no session.
    Unmounted,
    /// The process runs and takes the terminal's input.
    Running(Session),
    /// The process exited, and the terminal reported it. The session keeps
    /// its scrollback and selection.
    Exited(Session),
}

impl Life {
    /// Borrow the session, live or exited.
    fn session(&self) -> Option<&Session> {
        match self {
            Self::Unmounted => None,
            Self::Running(session) | Self::Exited(session) => Some(session),
        }
    }

    /// Borrow the session mutably, live or exited.
    fn session_mut(&mut self) -> Option<&mut Session> {
        match self {
            Self::Unmounted => None,
            Self::Running(session) | Self::Exited(session) => Some(session),
        }
    }

    /// Borrow the session of a process that still runs, which alone takes
    /// input. A process that exited before the terminal observed it does not.
    fn running(&self) -> Option<&Session> {
        match self {
            Self::Running(session) if !session.child_exited() => Some(session),
            _ => None,
        }
    }

    /// Move a running session whose process has exited to `Exited`, and
    /// return whether this call reported the exit.
    fn report_exit(&mut self) -> bool {
        match mem::replace(self, Self::Unmounted) {
            Self::Running(session) if session.child_exited() => {
                *self = Self::Exited(session);
                true
            }
            life => {
                *self = life;
                false
            }
        }
    }
}

/// Terminal widget backed by `itty`.
///
/// A press takes the focus. While the program reports the mouse, it gets the
/// events that its mouse mode asks for, and the terminal selects no text. Else
/// a drag selects text until the button goes up, also outside the terminal.
pub struct Terminal {
    /// User-provided configuration.
    config: TerminalConfig,
    /// The process and its session.
    life: Life,
    /// Most recent terminal size.
    last_size: TerminalSize,
    /// Cursor the child program shows, cached for rendering.
    cursor: Option<(geom::Point, CursorRequest)>,
    /// The cell of the press that a selection drag starts from, in viewport
    /// coordinates, until the button goes up.
    selection_drag: Option<geom::Point>,
    /// Multi-click tracking state.
    last_click: ClickTracker,
    /// The wake that the session's output uses once the terminal stops
    /// polling.
    wake: WakeSlot,
    /// What the process copied, on its way to the clipboard.
    copied: CopySlot,
}

impl Terminal {
    /// Construct a new terminal widget with the provided configuration.
    pub fn new(config: TerminalConfig) -> Self {
        Self {
            config,
            life: Life::Unmounted,
            last_size: TerminalSize {
                columns: DEFAULT_COLUMNS,
                rows: DEFAULT_LINES,
            },
            cursor: None,
            selection_drag: None,
            last_click: ClickTracker::default(),
            wake: WakeSlot::default(),
            copied: CopySlot::default(),
        }
    }

    /// Replace what [`TerminalConfig::with_on_exit`] sets.
    ///
    /// A terminal reports the exit in a poll, once. One that has reported it
    /// posts nothing to a callback set later, and [`Terminal::exited`] tells
    /// the host that the process is gone.
    pub fn set_on_exit(&mut self, callback: Callback<NodeId>) {
        self.config.on_exit = Some(callback);
    }

    /// Return whether the terminal's process has exited.
    ///
    /// A terminal without a session, before it mounts, reports false.
    pub fn exited(&self) -> bool {
        self.session().is_some_and(|session| session.child_exited())
    }

    /// Return whether a program other than the terminal's own process runs
    /// in its foreground, as when a shell runs a command. A shell at its
    /// prompt, a process that has exited, and a terminal without a session
    /// report false.
    pub fn runs_program(&self) -> bool {
        self.session()
            .is_some_and(|session| session.runs_foreground_program())
    }

    /// Lazily create the backend session.
    fn mount_session(&mut self) -> Result<()> {
        if !matches!(self.life, Life::Unmounted) {
            return Ok(());
        }

        let cfg = terminal_config(&self.config, self.last_size);
        // Child coordinates are still cells. Install the policy before
        // starting the process so its first probe sees the actual host.
        let mut session =
            Session::from_config_for_host(&cfg, child_capabilities()).map_err(Error::app)?;
        self.attach(&mut session);

        self.life = Life::Running(session);
        Ok(())
    }

    /// Let the session's event loop hand over what the process copies, and
    /// wake the terminal when it has parsed output, once the slot is armed.
    ///
    /// The terminal stops polling once it reports the exit, but the event loop
    /// reads the last output after it marks the process exited, so that
    /// output, or a copy in it, can come after the report, and reaches the
    /// terminal on this wake.
    fn attach(&self, session: &mut Session) {
        session.set_clipboard_handler(Arc::new(self.copied.clone()));
        session
            .proxy_loop
            .add_repaint_notifier(Arc::new(self.wake.clone()));
    }

    /// Borrow the live backend session.
    fn session(&self) -> Option<&Session> {
        self.life.session()
    }

    /// Borrow the live backend session mutably.
    fn session_mut(&mut self) -> Option<&mut Session> {
        self.life.session_mut()
    }

    /// Return the callback for the exit when this observation is the first to
    /// see the process exited, so that the caller posts to it once.
    fn observe_exit(&mut self) -> Option<Callback<NodeId>> {
        if self.life.report_exit() {
            self.config.on_exit.clone()
        } else {
            None
        }
    }

    /// Ensure the terminal grid matches the current view.
    fn ensure_size(&mut self, expanse: geom::Size) {
        let size = TerminalSize::from_expanse(expanse);
        if self.last_size == size {
            return;
        }

        self.last_size = size;
        if let Some(session) = self.session_mut() {
            drop(session.resize_grid_and_pty(size.columns, size.rows, 1.0));
        }
    }

    /// Return the current backend state snapshot.
    fn state(&self) -> Option<TerminalState> {
        self.session().map(Session::state)
    }

    /// Clear the current viewport selection overlay.
    fn clear_selection(&mut self) {
        if let Some(session) = self.session_mut() {
            session.set_selection(None);
        }
        self.selection_drag = None;
    }

    /// Update the viewport selection overlay between two points.
    fn set_selection(&mut self, start: geom::Point, end: geom::Point) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        let Some(session) = self.session_mut() else {
            return false;
        };
        let start_line = start.y as i32 - state.display_offset as i32;
        let end_line = end.y as i32 - state.display_offset as i32;

        session.set_selection(Some(SelectionSpec {
            start_line,
            start_col: start.x as usize,
            end_line,
            end_col: end.x as usize,
            block: false,
        }));
        true
    }

    /// Translate a mouse location into a clamped terminal grid point.
    fn selection_point(&self, location: geom::Point) -> Option<geom::Point> {
        let state = self.state()?;
        let x = location.x.min(state.cols.saturating_sub(1) as u32);
        let y = location.y.min(state.lines.saturating_sub(1) as u32);
        Some(geom::Point { x, y })
    }

    /// Select a single semantic word around the provided viewport point.
    fn select_word(&mut self, point: geom::Point) -> bool {
        let Some(line) = self
            .session()
            .and_then(|session| session.line_text(point.y as usize))
        else {
            return false;
        };

        let mut column = 0;
        let spans: Vec<_> = text::graphemes(&line)
            .map(|grapheme| {
                let start = column;
                column += text::grapheme_width(grapheme);
                (start, column, grapheme.chars().all(char::is_whitespace))
            })
            .collect();
        let Some(index) = spans
            .iter()
            .position(|&(start, end, _)| start <= point.x as usize && (point.x as usize) < end)
        else {
            return self.set_selection(point, point);
        };
        if spans[index].2 {
            return self.set_selection(point, point);
        }
        let mut first = index;
        while first > 0 && !spans[first - 1].2 {
            first -= 1;
        }
        let mut last = index;
        while last + 1 < spans.len() && !spans[last + 1].2 {
            last += 1;
        }
        let start = spans[first].0;
        let end = spans[last].1.saturating_sub(1);

        self.set_selection(
            geom::Point {
                x: start as u32,
                y: point.y,
            },
            geom::Point {
                x: end as u32,
                y: point.y,
            },
        )
    }

    /// Select the full viewport line containing the provided point.
    fn select_line(&mut self, point: geom::Point) -> bool {
        let Some(state) = self.state() else {
            return false;
        };
        self.set_selection(
            geom::Point { x: 0, y: point.y },
            geom::Point {
                x: state.cols.saturating_sub(1) as u32,
                y: point.y,
            },
        )
    }

    /// Handle a press at `location`, for a click at `now`, and return whether
    /// the terminal took it.
    ///
    /// The first click of a run drops the selection and anchors the next one,
    /// which starts at the first drag. The second and the third click select
    /// the word and the line.
    fn handle_selection_start(&mut self, location: geom::Point, now: Instant) -> bool {
        let Some(point) = self.selection_point(location) else {
            return false;
        };

        match self.last_click.count(point, now) {
            2 => {
                self.selection_drag = None;
                self.select_word(point)
            }
            3 => {
                self.selection_drag = None;
                self.select_line(point)
            }
            _ => {
                self.clear_selection();
                self.selection_drag = Some(point);
                true
            }
        }
    }

    /// Update the active selection while dragging.
    fn handle_selection_update(&mut self, location: geom::Point) -> bool {
        let Some(anchor) = self.selection_drag else {
            return false;
        };
        let Some(point) = self.selection_point(location) else {
            return false;
        };
        self.set_selection(anchor, point)
    }

    /// Finalize the current selection.
    fn handle_selection_end(&mut self) -> bool {
        self.selection_drag.take().is_some()
    }

    /// Send a mouse event to the program when the mode it set asks for it.
    fn send_mouse_sequence(session: &Session, event: &mouse::MouseEvent, state: &TerminalState) {
        let Some(bytes) = encode_mouse(event, state) else {
            return;
        };
        drop(session.send_input_bytes(bytes, "mouse"));
    }

    /// Send pasted content to a running process, and return whether one
    /// took it.
    fn handle_paste(&mut self, content: &str) -> bool {
        if self.life.running().is_none() {
            return false;
        }
        self.clear_selection();
        if let Some(session) = self.life.running() {
            drop(session.paste(content));
        }
        true
    }

    /// Classify one key without running its effect.
    ///
    /// Scrollback and copy keys work while a session remains; only a running
    /// process takes other keys.
    fn classify_key(&self, key: key::Key) -> Option<TerminalKey> {
        self.session()?;
        if key.mods.shift {
            match key.key {
                key::KeyCode::PageUp => return Some(TerminalKey::ScrollPageUp),
                key::KeyCode::PageDown => return Some(TerminalKey::ScrollPageDown),
                _ => {}
            }
        }
        if key.mods.ctrl && key.mods.shift && matches!(key.key, key::KeyCode::Char('c' | 'C')) {
            return Some(TerminalKey::CopySelection);
        }
        self.life.running()?;
        map_key(key).map(TerminalKey::Forward)
    }

    /// Return whether the terminal enabled focus reporting.
    fn focus_reporting(&self) -> bool {
        self.state().is_some_and(|state| state.modes.focus_in_out)
    }

    /// Forward a focus change to a running process as a focus report.
    fn sync_focus(&self, focused: bool) {
        if !self.focus_reporting() {
            return;
        }
        if let Some(session) = self.life.running() {
            session.send_focus_report(focused);
        }
    }
}

impl Widget for Terminal {
    fn render(&mut self, rndr: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let view = ctx.view();
        let content_size = view.content_size();
        if content_size.w == 0 || content_size.h == 0 {
            self.cursor = None;
            return Ok(());
        }

        self.ensure_size(content_size);
        let Some(session) = self.session() else {
            return Ok(());
        };

        let state = session.state();
        let runs = session.visible_runs();
        let selection = session.selection();
        let child_exited = session.child_exited();
        let child_exit_code = session.child_exit_code().unwrap_or(1);
        self.cursor = cursor_from_state(&state, session.cursor_blink_enabled());

        for (row_idx, line) in runs.iter().enumerate() {
            for run in line {
                render_run(
                    rndr,
                    view.content_origin(),
                    row_idx,
                    run,
                    selection,
                    state.display_offset,
                )?;
            }
        }

        if child_exited {
            let message = format!("Process exited (status {child_exit_code})");
            let size = geom::Size::new(text::width(&message), 1);
            let line = view.view_rect_local().centered(size).line(0);
            rndr.text("text", line, &message)?;
        }

        if ctx.is_focused()
            && let Some((location, request)) = &self.cursor
        {
            let origin = view.content_origin();
            let location = origin.translate(location.x.into(), location.y.into());
            rndr.cursor(location, request.clone());
        }

        Ok(())
    }

    fn on_event(&mut self, event: &input::Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        if self.session().is_none() {
            return Ok(EventOutcome::Ignore);
        }

        let handled = match event {
            input::Event::Paste(content) => self.handle_paste(content),
            input::Event::Mouse(mouse_event) if mouse_event.action == mouse::Action::Leave => false,
            input::Event::Mouse(mouse_event) => {
                if mouse_event.action == mouse::Action::Down {
                    ctx.set_focus(ctx.node_id())?;
                }
                let Some(state) = self.state() else {
                    return Ok(EventOutcome::Ignore);
                };

                let mouse_reporting = state.modes.mouse_report_click
                    || state.modes.mouse_drag
                    || state.modes.mouse_motion;
                // Only a running process reports the mouse. It takes the
                // whole mouse, so an event that it did not ask for ends here,
                // and so does the drag of a selection.
                if mouse_reporting && let Some(session) = self.life.running() {
                    Self::send_mouse_sequence(session, mouse_event, &state);
                    self.selection_drag = None;
                    ctx.release_mouse()?;
                    return Ok(EventOutcome::Handle);
                }
                // A drag ends when the terminal loses the mouse, as to a modal
                // that opens.
                if !ctx.has_mouse_capture() {
                    self.selection_drag = None;
                }

                match mouse_event.action {
                    mouse::Action::ScrollUp => {
                        if let Some(session) = self.session_mut() {
                            session.scroll_delta(session.scroll_wheel_step());
                        }
                        true
                    }
                    mouse::Action::ScrollDown => {
                        if let Some(session) = self.session_mut() {
                            session.scroll_delta(-session.scroll_wheel_step());
                        }
                        true
                    }
                    mouse::Action::Down if mouse_event.button == mouse::Button::Left => {
                        // The drag goes on outside the terminal, and a release
                        // anywhere ends it.
                        ctx.capture_mouse()?;
                        self.handle_selection_start(mouse_event.location.to_point(), ctx.now())
                    }
                    mouse::Action::Drag if mouse_event.button == mouse::Button::Left => {
                        self.handle_selection_update(mouse_event.location.to_point())
                    }
                    mouse::Action::Up if mouse_event.button == mouse::Button::Left => {
                        ctx.release_mouse()?;
                        self.handle_selection_end()
                    }
                    _ => false,
                }
            }
            input::Event::FocusGained => {
                self.sync_focus(true);
                true
            }
            input::Event::FocusLost => {
                self.sync_focus(false);
                true
            }
            _ => false,
        };
        Ok(EventOutcome::from_handled(handled))
    }

    fn accepts_key(&self, key: key::Key, _context: &dyn ViewContext) -> bool {
        self.classify_key(key).is_some()
    }

    fn on_key(&mut self, key: key::Key, context: &mut dyn Context) -> Result<()> {
        match self.classify_key(key) {
            Some(TerminalKey::ScrollPageUp) => {
                if let Some(session) = self.session_mut() {
                    session.scroll_page_up();
                }
            }
            Some(TerminalKey::ScrollPageDown) => {
                if let Some(session) = self.session_mut() {
                    session.scroll_page_down();
                }
            }
            Some(TerminalKey::CopySelection) => {
                if let Some(text) = self.session().and_then(Session::copy_selection) {
                    context.copy(text)?;
                }
            }
            Some(TerminalKey::Forward(mapped)) => {
                self.clear_selection();
                if let Some(session) = self.life.running() {
                    drop(session.send_key(mapped));
                }
            }
            None => {}
        }
        Ok(())
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        c.wrap()
    }

    fn canvas(&self, view: Size, _ctx: &CanvasContext) -> Size {
        view
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }

    fn poll(&mut self, ctx: &mut dyn Context) -> Result<Option<Duration>> {
        if let Some(callback) = self.observe_exit() {
            ctx.post(&callback.call(ctx.node_id()))?;
        }
        if matches!(self.life, Life::Exited(_)) {
            self.wake.update(|wake| wake.armed = true);
        }
        // After the wake is armed, so a copy that comes later wakes the
        // terminal.
        if let Some(text) = self.copied.take()
            && let Err(error) = ctx.copy(text)
        {
            // A failed poll would drop the exit call that this one posts.
            let why = error.message();
            ctx.notify(NoticePost::warning(format!("copy failed: {why}")))?;
        }
        // An exited terminal's last output wakes it rather than a timer, and
        // an unmounted terminal has none to drain.
        Ok(matches!(self.life, Life::Running(_)).then(|| Duration::from_millis(POLL_INTERVAL_MS)))
    }

    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        let handle = ctx.wake_handle(PollLifetime::Node)?;
        self.wake.update(|wake| wake.handle = Some(handle));
        self.mount_session()
    }
}

/// Convert a Canopy color into an `itty` hex wrapper.
fn canopy_hex(color: Color) -> Hex {
    let (r, g, b) = color.rgb();
    Hex::from_rgb(itty_core::Rgb { r, g, b })
}

/// The embedded terminal cannot yet forward borders or pixel mouse reports.
fn child_capabilities() -> HostCapabilities {
    HostCapabilities {
        cell_borders: false,
        pixel_mouse: false,
        ..HostCapabilities::default()
    }
}

/// Build an `itty` config from Canopy's terminal config.
fn terminal_config(config: &TerminalConfig, size: TerminalSize) -> EguiTTYConfig {
    let mut builder = EguiTTYConfigBuilder::new()
        .grid_fixed(size.columns, size.rows)
        .scrollback_lines(DEFAULT_SCROLLBACK)
        .kitty_keyboard(true)
        .palette_inline(default_palette());

    if let Some(argv) = &config.command
        && let Some((program, args)) = argv.split_first()
    {
        builder = builder
            .pty_shell(program.clone())
            .pty_args(args.iter().cloned());
    }
    if let Some(cwd) = &config.cwd {
        builder = builder.pty_working_dir(cwd.clone());
    }
    for (key, value) in &config.env {
        builder = builder.pty_env_var(key.clone(), value.clone());
    }
    builder.build()
}

/// One key action the terminal can take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TerminalKey {
    /// Scroll the scrollback up one page.
    ScrollPageUp,
    /// Scroll the scrollback down one page.
    ScrollPageDown,
    /// Copy the current selection to the clipboard.
    CopySelection,
    /// Forward an encoded key to the process.
    Forward(IttyKey),
}

/// Convert a Canopy key into an `itty` key.
fn map_key(key: key::Key) -> Option<IttyKey> {
    let mut modifiers = IttyModifiers::empty();
    if key.mods.shift {
        modifiers |= IttyModifiers::SHIFT;
    }
    if key.mods.ctrl {
        modifiers |= IttyModifiers::CTRL;
    }
    if key.mods.alt {
        modifiers |= IttyModifiers::ALT;
    }

    let code = match key.key {
        key::KeyCode::Backspace => IttyKeyCode::Backspace,
        key::KeyCode::Enter => IttyKeyCode::Enter,
        key::KeyCode::Left => IttyKeyCode::ArrowLeft,
        key::KeyCode::Right => IttyKeyCode::ArrowRight,
        key::KeyCode::Up => IttyKeyCode::ArrowUp,
        key::KeyCode::Down => IttyKeyCode::ArrowDown,
        key::KeyCode::Home => IttyKeyCode::Home,
        key::KeyCode::End => IttyKeyCode::End,
        key::KeyCode::PageUp => IttyKeyCode::PageUp,
        key::KeyCode::PageDown => IttyKeyCode::PageDown,
        key::KeyCode::Tab | key::KeyCode::BackTab => IttyKeyCode::Tab,
        key::KeyCode::Delete => IttyKeyCode::Delete,
        key::KeyCode::Insert => IttyKeyCode::Insert,
        key::KeyCode::Esc => IttyKeyCode::Escape,
        key::KeyCode::F(1) => IttyKeyCode::F1,
        key::KeyCode::F(2) => IttyKeyCode::F2,
        key::KeyCode::F(3) => IttyKeyCode::F3,
        key::KeyCode::F(4) => IttyKeyCode::F4,
        key::KeyCode::F(5) => IttyKeyCode::F5,
        key::KeyCode::F(6) => IttyKeyCode::F6,
        key::KeyCode::F(7) => IttyKeyCode::F7,
        key::KeyCode::F(8) => IttyKeyCode::F8,
        key::KeyCode::F(9) => IttyKeyCode::F9,
        key::KeyCode::F(10) => IttyKeyCode::F10,
        key::KeyCode::F(11) => IttyKeyCode::F11,
        key::KeyCode::F(12) => IttyKeyCode::F12,
        key::KeyCode::Char(ch) => IttyKeyCode::Char(ch),
        _ => return None,
    };

    Some(IttyKey { code, modifiers })
}

/// Convert the child program's cursor into a cursor declaration.
///
/// The child sets the color and the blink. A block stays a block. An
/// underline or a bar becomes an underline: a bar cannot be drawn in a cell
/// grid, and a thin cursor keeps its meaning of insertion.
fn cursor_from_state(state: &TerminalState, blink: bool) -> Option<(geom::Point, CursorRequest)> {
    let (row, col) = state.cursor.grid_pos?;
    if !state.cursor.visible_in_viewport {
        return None;
    }

    let shape = match state.cursor.shape.as_str() {
        "Underline" | "Beam" => cursor::CursorShape::Underline,
        _ => cursor::CursorShape::Block,
    };
    let color = state.cursor.color;
    let request = CursorRequest::new(cursor::TERMINAL)
        .with_shape(shape)
        .with_color(Color::Rgb {
            r: color.r,
            g: color.g,
            b: color.b,
        })
        .with_motion(if blink {
            cursor::CursorMotion::BLINK
        } else {
            cursor::CursorMotion::Steady
        });
    Some((
        geom::Point {
            x: col as u32,
            y: row as u32,
        },
        request,
    ))
}

/// Render one styled run from the backend snapshot into Canopy cells.
fn render_run(
    rndr: &mut Render,
    origin: geom::Point,
    row_idx: usize,
    run: &StyledRunPublic,
    selection: Option<SelectionSnapshot>,
    display_offset: usize,
) -> Result<()> {
    // Apply effects once to each variant after the raw selection color swap.
    let base = ResolvedStyle::new(
        Color::Rgb {
            r: run.fg.r(),
            g: run.fg.g(),
            b: run.fg.b(),
        },
        run.bg.map_or(DEFAULT_BACKGROUND, |color| Color::Rgb {
            r: color.r(),
            g: color.g(),
            b: color.b(),
        }),
        AttrSet {
            bold: run.bold,
            italic: run.italic,
            underline: run.underline,
            crossedout: run.strikethrough,
            ..AttrSet::default()
        },
    );

    let selected = rndr.apply_effects(Style {
        fg: base.bg.into(),
        bg: base.fg.into(),
        attrs: base.attrs,
    });
    let base = rndr.apply_effects(Style {
        fg: base.fg.into(),
        bg: base.bg.into(),
        attrs: base.attrs,
    });

    let bounds = geom::Rect::new(
        origin.x.saturating_add(run.start_col as u32),
        origin.y.saturating_add(row_idx as u32),
        run.end_col.saturating_sub(run.start_col) as u32,
        1,
    );
    let mut col = run.start_col;
    for grapheme in text::graphemes(&run.text) {
        let width = text::grapheme_width(grapheme);
        let style = if selection_contains(selection, row_idx, col, display_offset) {
            &selected
        } else {
            &base
        };
        let point = geom::Point {
            x: origin.x.saturating_add(col as u32),
            y: origin.y.saturating_add(row_idx as u32),
        };
        rndr.put_grapheme(style.resolve_at(bounds, point), point, grapheme)?;
        col += width;
    }
    Ok(())
}

/// Return true when a viewport selection contains the given cell.
fn selection_contains(
    selection: Option<SelectionSnapshot>,
    row: usize,
    col: usize,
    display_offset: usize,
) -> bool {
    let Some(selection) = selection else {
        return false;
    };
    let row = row as i32 - display_offset as i32;
    if selection.block {
        let start_row = selection.start_line.min(selection.end_line);
        let end_row = selection.start_line.max(selection.end_line);
        let start_col = selection.start_col.min(selection.end_col);
        let end_col = selection.start_col.max(selection.end_col);
        return (start_row..=end_row).contains(&row) && (start_col..=end_col).contains(&col);
    }
    if row < selection.start_line || row > selection.end_line {
        return false;
    }
    if selection.start_line == selection.end_line {
        let start_col = selection.start_col.min(selection.end_col);
        let end_col = selection.start_col.max(selection.end_col);
        return (start_col..=end_col).contains(&col);
    }
    if row == selection.start_line {
        return col >= selection.start_col;
    }
    if row == selection.end_line {
        return col <= selection.end_col;
    }
    true
}

/// Encode a Canopy mouse event into terminal escape sequences, or return
/// `None` for a drag or a move that the mode of the program does not ask for.
/// Mode 1002 asks for drags, and mode 1003 asks for every move.
fn encode_mouse(event: &mouse::MouseEvent, state: &TerminalState) -> Option<Vec<u8>> {
    let reported = match event.action {
        mouse::Action::Drag => state.modes.mouse_drag || state.modes.mouse_motion,
        mouse::Action::Moved => state.modes.mouse_motion,
        _ => true,
    };
    if !reported {
        return None;
    }
    let cols = state.cols.max(1) as u32;
    let rows = state.lines.max(1) as u32;
    let location = event.location.to_point();
    let x = location.x.min(cols.saturating_sub(1)) + 1;
    let y = location.y.min(rows.saturating_sub(1)) + 1;

    let mut cb = match event.action {
        mouse::Action::ScrollUp => 64,
        mouse::Action::ScrollDown => 65,
        mouse::Action::ScrollLeft => 66,
        mouse::Action::ScrollRight => 67,
        _ => match event.button {
            mouse::Button::Left => 0,
            mouse::Button::Middle => 1,
            mouse::Button::Right => 2,
            mouse::Button::None => 3,
        },
    };

    if event.action == mouse::Action::Up && !state.modes.mouse_sgr {
        cb = 3;
    }
    if matches!(event.action, mouse::Action::Moved | mouse::Action::Drag) {
        cb |= 32;
    }
    if event.modifiers.shift {
        cb |= 4;
    }
    if event.modifiers.alt {
        cb |= 8;
    }
    if event.modifiers.ctrl {
        cb |= 16;
    }

    if state.modes.mouse_sgr {
        let suffix = if event.action == mouse::Action::Up {
            'm'
        } else {
            'M'
        };
        let sequence = format!("\x1b[<{cb};{x};{y}{suffix}");
        return Some(sequence.into_bytes());
    }

    let cb = (cb + 32).min(255) as u8;
    let x = (x + 32).min(255) as u8;
    let y = (y + 32).min(255) as u8;
    Some(vec![0x1b, b'[', b'M', cb, x, y])
}

#[cfg(test)]
mod tests {
    use std::{path::Path, sync::Arc, time::Instant};

    use canopy::{
        CanopyBuilder,
        desktop::{Clip, Desktop},
        error::ScriptErrorKind,
        input::{key, mouse},
        layout::{Layout, LayoutOverride},
        render::TermBuf,
        runtime::{NoticeLevel, TurnInput},
        style::{
            GradientSpec, GradientStop, Paint, effects,
            effects::{Effect, StyleEffect},
        },
        testing::harness::Harness,
    };
    use itty_core::{StreamInput, clipboard::SystemClipboard, colors::Rgba8, palette::builtin};

    use super::*;
    use crate::Container;

    #[test]
    fn the_environment_reaches_the_process_config() {
        let config = TerminalConfig::new()
            .with_cwd("/work")
            .with_env("PWD", "/old")
            .with_env("PWD", "/work")
            .with_env("OTHER", "1");
        let built = terminal_config(
            &config,
            TerminalSize {
                columns: 80,
                rows: 24,
            },
        );
        assert_eq!(built.pty.working_dir.as_deref(), Some(Path::new("/work")));
        assert_eq!(built.pty.env.get("PWD").map(String::as_str), Some("/work"));
        assert_eq!(built.pty.env.get("OTHER").map(String::as_str), Some("1"));
    }

    #[test]
    fn embedded_terminals_do_not_advertise_outer_geometry() {
        let host = child_capabilities();
        assert!(!host.cell_borders && !host.pixel_mouse);
        let (terminal, input) = stream_terminal();
        feed(
            &terminal,
            b"\x1bP1+bcell-border;q\x1b\\\x1b[?1016h\x1b[?1016$p",
        );
        assert_eq!(
            input.try_recv(),
            Some(StreamInput::Bytes(b"\x1b[?1016;0$y".to_vec()))
        );
        assert_eq!(input.try_recv(), None);
    }

    #[test]
    fn a_running_terminal_accepts_the_keys_it_can_encode() -> Result<()> {
        let (terminal, _receiver) = stream_terminal();
        CanopyBuilder::new().build()?.with_root_context(|ctx| {
            for (specs, accepts) in [
                (
                    "a Z 2 ctrl-a alt-x ctrl-shift-c shift-pageup pagedown up f1 esc enter \
                     backspace tab insert delete home end",
                    true,
                ),
                ("capslock printscreen null keypadbegin", false),
            ] {
                for spec in specs.split_whitespace() {
                    let key = key::Key::parse_spec(spec).expect("valid key spec");
                    assert_eq!(terminal.accepts_key(key, ctx), accepts, "{spec}");
                }
            }
            Ok(())
        })
    }

    fn stream_terminal() -> (Terminal, itty_core::StreamInputReceiver) {
        let (mut session, receiver) =
            Session::new_stream(DEFAULT_COLUMNS, DEFAULT_LINES, builtin::one_dark())
                .expect("stream terminal");
        let mut terminal = Terminal::new(TerminalConfig::default());
        terminal.attach(&mut session);
        terminal.life = Life::Running(session);
        (terminal, receiver)
    }

    /// Give `bytes` to the terminal as output of its process.
    fn feed(terminal: &Terminal, bytes: &[u8]) {
        let session = terminal.session().expect("session");
        session.feed_stream_output(bytes).expect("feed output");
    }

    /// A viewport larger than the screen that holds one terminal.
    struct TerminalHost(Option<Terminal>);

    impl Widget for TerminalHost {
        fn canvas(&self, _view: geom::Size, _ctx: &CanvasContext) -> geom::Size {
            geom::Size::new(200, 200)
        }

        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            let terminal = self.0.take().expect("terminal mounts once");
            let terminal = ctx.add_child(ctx.node_id(), terminal)?;
            ctx.set_layout_override(terminal, LayoutOverride::fill())
        }
    }

    /// A host that opens a terminal on a key, for a program that does not
    /// exist.
    struct MissingShell;

    impl Widget for MissingShell {
        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }

        fn accepts_key(&self, _key: key::Key, _ctx: &dyn ViewContext) -> bool {
            true
        }

        fn on_key(&mut self, _key: key::Key, ctx: &mut dyn Context) -> Result<()> {
            let config = TerminalConfig::new().with_program(["/nonexistent/shell"]);
            ctx.add_child(ctx.node_id(), Terminal::new(config))?;
            Ok(())
        }
    }

    #[test]
    fn a_program_that_does_not_start_is_a_notice() -> Result<()> {
        let mut harness = Harness::builder(MissingShell).size(20, 6).build()?;
        harness.key('t')?;
        let notices = harness.canopy.notices();
        assert_eq!(notices.len(), 1, "{notices:?}");
        let failure = notices[0].failure.expect("a caught failure");
        assert_eq!(failure.kind, ScriptErrorKind::App, "{notices:?}");
        assert!(
            harness
                .canopy
                .with_root_view(|ctx| ctx.children_of(harness.root))
                .is_empty(),
            "the terminal that failed to mount is not in the tree"
        );
        harness.render()
    }

    #[test]
    fn terminal_wheel_input_never_scrolls_an_enclosing_viewport() -> Result<()> {
        let (terminal, _receiver) = stream_terminal();
        let mut harness = Harness::builder(TerminalHost(Some(terminal)))
            .size(20, 6)
            .build()?;
        let host = harness.root;
        let terminal = harness
            .canopy
            .with_root_view(|context| context.children_of(host)[0]);
        let wheel = |harness: &mut Harness, action| {
            harness.mouse(mouse::MouseEvent {
                offset: None,
                action,
                button: mouse::Button::None,
                modifiers: key::Empty,
                location: geom::PointI32 { x: 2, y: 2 },
            })
        };
        let host_scroll = |harness: &Harness| {
            harness
                .canopy
                .with_root_view(|context| context.view_of(host).expect("host").scroll)
        };

        // Scrollback handles the wheel while the program does not report
        // the mouse, and the program receives it once it does.
        wheel(&mut harness, mouse::Action::ScrollDown)?;
        wheel(&mut harness, mouse::Action::ScrollUp)?;
        assert_eq!(host_scroll(&harness), geom::Point::ZERO);
        harness.with_widget(terminal, |terminal: &mut Terminal| {
            terminal
                .session()
                .expect("session")
                .feed_stream_output(b"\x1b[?1000h")
                .expect("enable mouse reports");
        });
        wheel(&mut harness, mouse::Action::ScrollDown)?;
        assert_eq!(host_scroll(&harness), geom::Point::ZERO);
        Ok(())
    }

    /// Paint one run of mixed-width graphemes.
    struct GraphemeRun;

    impl Widget for GraphemeRun {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn render(&mut self, render: &mut Render, _ctx: &dyn ViewContext) -> Result<()> {
            let run = StyledRunPublic {
                text: "A⚡e\u{301}B".to_string(),
                fg: Rgba8 {
                    r: 255,
                    g: 255,
                    b: 255,
                    a: 255,
                },
                bg: None,
                italic: false,
                underline: false,
                strikethrough: false,
                bold: false,
                hyperlink: None,
                start_col: 0,
                end_col: 5,
            };
            render_run(render, geom::Point::default(), 0, &run, None, 0)
        }
    }

    #[test]
    fn renders_terminal_graphemes_with_their_cell_widths() -> Result<()> {
        let mut canopy = CanopyBuilder::new().build()?;
        canopy.with_root_context(|ctx| {
            ctx.set_layout_override(ctx.node_id(), LayoutOverride::fill())?;
            ctx.add_child(ctx.node_id(), GraphemeRun).map(|_| ())
        })?;
        let mut harness = Harness::from_canopy(canopy, geom::Size::new(6, 1))?;
        harness.render()?;
        assert_eq!(
            harness.buf().rows()[0],
            ["A", "⚡", "", "e\u{301}", "B", " "]
        );
        Ok(())
    }

    /// Exercise the run renderer as a child that inherits its parent's effects.
    struct EffectRun;

    impl Widget for EffectRun {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn render(&mut self, render: &mut Render, _ctx: &dyn ViewContext) -> Result<()> {
            let run = StyledRunPublic {
                text: "AB".to_string(),
                fg: Rgba8 {
                    r: 200,
                    g: 100,
                    b: 40,
                    a: 255,
                },
                bg: Some(Rgba8 {
                    r: 40,
                    g: 80,
                    b: 120,
                    a: 255,
                }),
                italic: true,
                underline: false,
                strikethrough: false,
                bold: false,
                hyperlink: None,
                start_col: 0,
                end_col: 2,
            };
            render_run(
                render,
                geom::Point::default(),
                0,
                &run,
                Some(SelectionSnapshot {
                    start_line: 0,
                    start_col: 1,
                    end_line: 0,
                    end_col: 1,
                    block: false,
                }),
                0,
            )
        }
    }

    fn render_effect_run(effects: Vec<(&'static str, Effect)>) -> Result<TermBuf> {
        let mut canopy = CanopyBuilder::new().build()?;
        canopy.with_root_context(|ctx| {
            ctx.set_layout_override(ctx.node_id(), LayoutOverride::fill())?;
            let _ = ctx.add_child(ctx.node_id(), EffectRun)?;
            for (key, effect) in effects {
                ctx.set_effect(ctx.node_id(), key, Some(effect))?;
            }
            Ok(())
        })?;
        let mut harness = Harness::from_canopy(canopy, geom::Size::new(2, 1))?;
        harness.render()?;
        Ok(harness.buf().clone())
    }

    #[test]
    fn terminal_runs_inherit_effects_once_for_both_selection_variants() -> Result<()> {
        for dimmed in [false, true] {
            let effects = if dimmed {
                vec![
                    ("test.dim", effects::brightness(0.5)),
                    ("test.bold", effects::bold()),
                ]
            } else {
                vec![]
            };
            let buf = render_effect_run(effects)?;
            let (fg, bg) = if dimmed {
                (
                    Color::Rgb {
                        r: 100,
                        g: 50,
                        b: 20,
                    },
                    Color::Rgb {
                        r: 20,
                        g: 40,
                        b: 60,
                    },
                )
            } else {
                (
                    Color::Rgb {
                        r: 200,
                        g: 100,
                        b: 40,
                    },
                    Color::Rgb {
                        r: 40,
                        g: 80,
                        b: 120,
                    },
                )
            };
            let attrs = AttrSet {
                bold: dimmed,
                italic: true,
                ..AttrSet::default()
            };
            let normal = buf.get(geom::Point { x: 0, y: 0 }).expect("normal cell");
            let selected = buf.get(geom::Point { x: 1, y: 0 }).expect("selected cell");
            assert_eq!(normal.ch, 'A');
            assert_eq!(selected.ch, 'B');
            assert_eq!(normal.style, ResolvedStyle::new(fg, bg, attrs));
            assert_eq!(selected.style, ResolvedStyle::new(bg, fg, attrs));
        }
        Ok(())
    }

    #[derive(Debug)]
    struct ForegroundGradient;

    impl StyleEffect for ForegroundGradient {
        fn apply(&self, mut style: Style) -> Style {
            style.fg = Paint::gradient(GradientSpec::with_stops(
                0.0,
                vec![GradientStop::new(0.0, Color::Blue)],
            ));
            style
        }
    }

    #[test]
    fn terminal_selection_swaps_raw_colors_before_custom_effects() -> Result<()> {
        let buf = render_effect_run(vec![("test.gradient", Arc::new(ForegroundGradient))])?;
        let normal = buf
            .get(geom::Point { x: 0, y: 0 })
            .expect("normal cell")
            .style;
        let selected = buf
            .get(geom::Point { x: 1, y: 0 })
            .expect("selected cell")
            .style;
        assert_eq!(normal.fg, Color::Blue);
        assert_eq!(selected.fg, Color::Blue);
        assert_eq!(
            normal.bg,
            Color::Rgb {
                r: 40,
                g: 80,
                b: 120
            }
        );
        assert_eq!(
            selected.bg,
            Color::Rgb {
                r: 200,
                g: 100,
                b: 40
            }
        );
        Ok(())
    }

    #[test]
    fn word_selection_uses_cell_columns_for_wide_and_combining_graphemes() {
        let (mut terminal, _receiver) = stream_terminal();
        terminal
            .session_mut()
            .expect("session")
            .set_visible_lines(&["界 e\u{301}x word".to_string()])
            .expect("seed lines");
        for (column, expected) in [
            (0, "界"),
            (1, "界"),
            (2, " "),
            (3, "e\u{301}x"),
            (4, "e\u{301}x"),
            (5, " "),
            (6, "word"),
            (9, "word"),
        ] {
            assert!(terminal.select_word(geom::Point { x: column, y: 0 }));
            assert_eq!(
                terminal
                    .session()
                    .and_then(Session::copy_selection)
                    .as_deref(),
                Some(expected),
                "column {column}"
            );
        }
    }

    #[test]
    fn mouse_button_releases_preserve_sgr_buttons_and_legacy_release_code() {
        let (terminal, _receiver) = stream_terminal();
        let mut state = terminal.state().expect("state");
        for sgr in [false, true] {
            state.modes.mouse_sgr = sgr;
            for (button, button_code) in [
                (mouse::Button::Left, 0),
                (mouse::Button::Middle, 1),
                (mouse::Button::Right, 2),
            ] {
                for action in [mouse::Action::Down, mouse::Action::Up] {
                    for (modifiers, modifier_code) in [
                        (key::Empty, 0),
                        (key::Shift, 4),
                        (key::Alt, 8),
                        (key::Ctrl, 16),
                        (key::Shift + key::Alt + key::Ctrl, 28),
                    ] {
                        let event = mouse::MouseEvent {
                            offset: None,
                            action,
                            button,
                            modifiers,
                            location: geom::PointI32 { x: 4, y: 6 },
                        };
                        let code = if action == mouse::Action::Up && !sgr {
                            3
                        } else {
                            button_code
                        } + modifier_code;
                        let expected = if sgr {
                            let suffix = if action == mouse::Action::Up {
                                'm'
                            } else {
                                'M'
                            };
                            format!("\x1b[<{code};5;7{suffix}").into_bytes()
                        } else {
                            vec![0x1b, b'[', b'M', code + 32, 37, 39]
                        };
                        assert_eq!(
                            encode_mouse(&event, &state),
                            Some(expected),
                            "sgr={sgr}, {button:?}, {action:?}, {modifiers:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn exited_reports_the_end_of_the_process() -> Result<()> {
        use std::thread;

        let mut terminal =
            Terminal::new(TerminalConfig::new().with_program(["sh", "-c", "exit 0"]));
        assert!(!terminal.exited(), "an unmounted terminal has no process");
        terminal.mount_session()?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !terminal.exited() {
            assert!(Instant::now() < deadline, "the process should exit");
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    /// Records the terminal that told it its process ended.
    #[derive(Default)]
    struct ExitHost {
        /// Whether the host replaces its callback once it has mounted the
        /// terminal.
        replaces: bool,
        /// Terminals whose exit call ran.
        exited: Vec<NodeId>,
        /// Terminals whose exit a later callback took.
        later: Vec<NodeId>,
    }

    #[canopy::derive_commands]
    impl ExitHost {
        /// Record an exit.
        #[command]
        fn ended(&mut self, _c: &mut dyn Context, node: NodeId) {
            self.exited.push(node);
        }

        /// Record an exit that a later callback takes.
        #[command]
        fn ended_later(&mut self, terminal: NodeId) {
            self.later.push(terminal);
        }
    }

    impl Widget for ExitHost {
        fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
            let terminal = c.add_child(
                c.node_id(),
                Terminal::new(
                    TerminalConfig::new()
                        .with_program(["sh", "-c", "exit 0"])
                        .with_on_exit(Self::callback_ended(c)),
                ),
            )?;
            if self.replaces {
                let later = Self::callback_ended_later(c);
                c.update(terminal, |terminal: &mut Terminal| {
                    terminal.set_on_exit(later);
                })?;
            }
            Ok(())
        }
    }

    #[test]
    fn the_exit_call_runs_once_when_the_process_ends() -> Result<()> {
        use canopy::testing::harness::Harness;
        let mut harness = Harness::builder(ExitHost::default())
            .configure(|setup| setup.add_commands::<ExitHost>())
            .size(20, 5)
            .build()?;
        harness.wait_until(Duration::from_secs(10), |harness| {
            Ok(harness.with_root_widget(|host: &mut ExitHost| !host.exited.is_empty()))
        })?;
        harness
            .wait_until(Duration::from_millis(100), |_| Ok(false))
            .ok();
        let exited = harness.with_root_widget(|host: &mut ExitHost| host.exited.clone());
        let terminal = harness.find_nodes("**/terminal")?;
        assert_eq!(exited, terminal, "one call, naming the terminal");
        Ok(())
    }

    #[test]
    fn a_set_exit_callback_replaces_the_one_of_the_configuration() -> Result<()> {
        use canopy::testing::harness::Harness;
        let mut harness = Harness::builder(ExitHost {
            replaces: true,
            ..ExitHost::default()
        })
        .configure(|setup| setup.add_commands::<ExitHost>())
        .size(20, 5)
        .build()?;
        harness.wait_until(Duration::from_secs(10), |harness| {
            Ok(harness.with_root_widget(|host: &mut ExitHost| {
                !(host.exited.is_empty() && host.later.is_empty())
            }))
        })?;
        let (exited, later) = harness
            .with_root_widget(|host: &mut ExitHost| (host.exited.clone(), host.later.clone()));
        assert_eq!(later, harness.find_nodes("**/terminal")?);
        assert!(exited.is_empty(), "{exited:?}");
        Ok(())
    }

    /// Removes each terminal whose exit call reaches it, as a host that reaps
    /// its terminals does.
    #[derive(Default)]
    struct ReapHost {
        /// The terminal the host mounted.
        terminal: Option<NodeId>,
        /// Terminals whose exit call ran, and whether each was removed.
        reaped: Vec<(NodeId, bool)>,
    }

    #[canopy::derive_commands]
    impl ReapHost {
        /// Remove the terminal that ended.
        #[command]
        fn ended(&mut self, c: &mut dyn Context, node: NodeId) -> Result<()> {
            let removed = c.remove_subtree(node).is_ok();
            self.reaped.push((node, removed));
            Ok(())
        }
    }

    impl Widget for ReapHost {
        fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
            self.terminal = Some(
                c.add_child(
                    c.node_id(),
                    Terminal::new(
                        TerminalConfig::new()
                            .with_program(["sh", "-c", "exit 0"])
                            .with_on_exit(Self::callback_ended(c)),
                    ),
                )?
                .into(),
            );
            Ok(())
        }
    }

    #[test]
    fn a_host_removes_an_ended_terminal_from_its_exit_call() -> Result<()> {
        use canopy::testing::harness::Harness;
        let mut harness = Harness::builder(ReapHost::default())
            .configure(|setup| setup.add_commands::<ReapHost>())
            .size(20, 5)
            .build()?;
        // The shell can exit before a lookup finds the terminal, so the host
        // names it.
        let terminal = harness.with_root_widget(|host: &mut ReapHost| host.terminal);
        harness.wait_until(Duration::from_secs(10), |harness| {
            Ok(harness.with_root_widget(|host: &mut ReapHost| !host.reaped.is_empty()))
        })?;
        // Later turns must not poll the removed terminal.
        harness
            .wait_until(Duration::from_millis(200), |_| Ok(false))
            .ok();
        let reaped = harness.with_root_widget(|host: &mut ReapHost| host.reaped.clone());
        assert_eq!(reaped.len(), 1, "one exit call");
        assert_eq!(Some(reaped[0].0), terminal);
        assert!(
            reaped[0].1,
            "the host removed the terminal from its exit call"
        );
        assert!(
            harness.find_nodes("**/terminal")?.is_empty(),
            "the terminal is gone"
        );
        assert!(
            harness.canopy.notices().is_empty(),
            "no failure, then or later"
        );
        Ok(())
    }

    /// Mount a terminal that runs `script` under `sh`, and wait for its
    /// process to exit.
    #[cfg(unix)]
    fn exited_terminal(script: &str, ready: impl Fn(&Terminal) -> bool) -> Result<Terminal> {
        use std::thread;

        let mut terminal = Terminal::new(TerminalConfig::new().with_program(["sh", "-c", script]));
        terminal.mount_session()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !(terminal.exited() && ready(&terminal)) {
            assert!(Instant::now() < deadline, "the process should exit");
            thread::sleep(Duration::from_millis(10));
        }
        Ok(terminal)
    }

    /// Build a left-button mouse event at a cell.
    fn left(action: mouse::Action, x: i32, y: i32) -> input::Event {
        input::Event::Mouse(mouse::MouseEvent {
            offset: None,
            action,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: geom::PointI32 { x, y },
        })
    }

    #[test]
    #[cfg(unix)]
    fn regression_an_exited_terminal_asks_for_no_more_polls() -> Result<()> {
        let mut app = CanopyBuilder::new().build()?;
        let (mut running, _receiver) = stream_terminal();
        let poll = app.with_root_context(|ctx| running.poll(ctx))?;
        assert!(poll.is_some(), "a running terminal drains its output");

        let mut terminal = exited_terminal("exit 0", |_| true)?;
        let first = app.with_root_context(|ctx| terminal.poll(ctx))?;
        let second = app.with_root_context(|ctx| terminal.poll(ctx))?;
        assert_eq!(first, None, "the poll that reports the exit is the last");
        assert_eq!(second, None);
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn regression_an_exited_terminal_keeps_only_its_own_keys() -> Result<()> {
        let mut app = CanopyBuilder::new().build()?;
        let mut terminal = exited_terminal("exit 0", |_| true)?;
        app.with_root_context(|ctx| {
            for (spec, accepts) in [
                ("a", false),
                ("enter", false),
                ("shift-pageup", true),
                ("shift-pagedown", true),
            ] {
                let key = key::Key::parse_spec(spec).expect("valid key spec");
                assert_eq!(terminal.accepts_key(key, ctx), accepts, "{spec}");
                terminal.on_key(key, ctx)?;
            }
            let copy = key::Ctrl + key::Shift + 'c';
            assert!(terminal.accepts_key(copy, ctx));
            terminal.on_key(copy, ctx)
        })
    }

    #[test]
    #[cfg(unix)]
    fn a_paste_has_brackets_only_for_a_program_that_asks() -> Result<()> {
        const LIMIT: Duration = Duration::from_secs(10);
        for (ask, bytes, shown) in [("", 3, "a^Mb"), ("\\033[?2004h", 15, "^[[200~a")] {
            let script = format!(
                "stty raw -echo; printf '{ask}ready'; head -c {bytes} | cat -v; exec sleep 60"
            );
            let config = TerminalConfig::new().with_program(["sh", "-c", &script]);
            let mut harness = Harness::builder(Terminal::new(config))
                .size(40, 5)
                .build()?;
            harness.wait_for_text(LIMIT, "ready");
            let paste = input::Event::Paste("a\nb".into());
            harness.canopy.turn(TurnInput::Events(vec![paste]))?;
            harness.wait_for_text(LIMIT, shown);
            assert_eq!(harness.tbuf().contains_text("200~"), !ask.is_empty());
        }
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn regression_an_exited_terminal_ignores_paste_and_selects_its_text() -> Result<()> {
        let mut app = CanopyBuilder::new().build()?;
        let mut terminal = exited_terminal("printf '\\033[?1000hhello'; exit 0", |terminal| {
            terminal
                .state()
                .is_some_and(|state| state.modes.mouse_report_click)
        })?;
        let paste =
            app.with_root_context(|ctx| terminal.on_event(&input::Event::Paste("x".into()), ctx))?;
        assert_eq!(paste, EventOutcome::Ignore, "no process takes the paste");

        for event in [
            left(mouse::Action::Down, 0, 0),
            left(mouse::Action::Drag, 4, 0),
            left(mouse::Action::Up, 4, 0),
        ] {
            let outcome = app.with_root_context(|ctx| terminal.on_event(&event, ctx))?;
            assert_eq!(outcome, EventOutcome::Handle);
        }
        let selected = terminal.session().and_then(Session::copy_selection);
        assert_eq!(
            selected.as_deref(),
            Some("hello"),
            "the left-on mouse reporting of a dead process does not take the mouse"
        );
        Ok(())
    }

    #[test]
    fn the_copy_key_copies_the_selection_through_the_runtime() -> Result<()> {
        let mut app = CanopyBuilder::new().build()?;
        let (mut terminal, _receiver) = stream_terminal();
        feed(&terminal, b"hello world");
        let copy = key::Ctrl + key::Shift + 'c';
        app.with_root_context(|ctx| terminal.on_key(copy, ctx))?;
        assert!(
            app.desktop_log().copied.is_empty(),
            "no selection, so the clipboard keeps what it holds"
        );
        app.with_root_context(|ctx| {
            for event in [
                left(mouse::Action::Down, 0, 0),
                left(mouse::Action::Drag, 4, 0),
                left(mouse::Action::Up, 4, 0),
            ] {
                terminal.on_event(&event, ctx)?;
            }
            terminal.on_key(copy, ctx)
        })?;
        assert_eq!(app.desktop_log().copied, ["hello".into()]);
        assert!(app.notices().is_empty(), "a selection copy is silent");
        Ok(())
    }

    #[test]
    fn a_plain_click_selects_nothing_and_drops_the_selection() -> Result<()> {
        let mut app = CanopyBuilder::new().build()?;
        let (mut terminal, _receiver) = stream_terminal();
        feed(&terminal, b"hello world");
        let mut send = |terminal: &mut Terminal, events: &[input::Event]| -> Result<()> {
            app.with_root_context(|ctx| {
                for event in events {
                    assert_eq!(terminal.on_event(event, ctx)?, EventOutcome::Handle);
                }
                Ok(())
            })
        };
        let selected = |terminal: &Terminal| terminal.session().and_then(Session::copy_selection);

        // Each press is far from the last one, so no two make a double click.
        send(&mut terminal, &[left(mouse::Action::Down, 2, 0)])?;
        assert_eq!(selected(&terminal), None, "the press alone");
        send(&mut terminal, &[left(mouse::Action::Up, 2, 0)])?;
        assert_eq!(selected(&terminal), None, "the click");
        send(
            &mut terminal,
            &[
                left(mouse::Action::Down, 6, 0),
                left(mouse::Action::Drag, 10, 0),
                left(mouse::Action::Up, 10, 0),
            ],
        )?;
        assert_eq!(selected(&terminal).as_deref(), Some("world"));
        send(
            &mut terminal,
            &[
                left(mouse::Action::Down, 1, 0),
                left(mouse::Action::Up, 1, 0),
            ],
        )?;
        assert_eq!(selected(&terminal), None, "a click elsewhere");

        let copy = key::Ctrl + key::Shift + 'c';
        app.with_root_context(|ctx| terminal.on_key(copy, ctx))?;
        assert!(app.desktop_log().copied.is_empty(), "nothing to copy");
        Ok(())
    }

    #[test]
    fn a_copy_of_the_program_goes_through_the_runtime() -> Result<()> {
        for exited in [false, true] {
            let (terminal, _receiver) = stream_terminal();
            let mut harness = Harness::builder(TerminalHost(Some(terminal)))
                .size(20, 4)
                .build()?;
            harness.render()?;
            if exited {
                harness.with_unique(|terminal: &mut Terminal, ctx| {
                    terminal.life = match mem::replace(&mut terminal.life, Life::Unmounted) {
                        Life::Running(session) => Life::Exited(session),
                        life => life,
                    };
                    // The poll that finds the exit reported is the last.
                    assert_eq!(terminal.poll(ctx)?, None);
                    Ok(())
                })?;
            }
            harness.with_unique(|terminal: &mut Terminal, _| {
                // Two copies before one poll leave the last.
                feed(terminal, b"\x1b]52;c;b25l\x07\x1b]52;c;dHdv\x07");
                Ok(())
            })?;
            harness.wait_until(Duration::from_secs(10), |harness| {
                let log = harness.canopy.desktop_log();
                Ok(log.copied.last() == Some(&"two".into()))
            })?;
            assert!(harness.canopy.notices().is_empty());
        }
        Ok(())
    }

    /// A session has the emulator's own clipboard from its start until the
    /// terminal attaches, and its program already runs then.
    #[test]
    fn the_emulator_has_no_clipboard_of_its_own() {
        assert_eq!(
            SystemClipboard.get_text(),
            Err("system clipboard support is disabled".into())
        );
    }

    /// A desktop without a clipboard or a browser.
    struct NoDesktop;

    impl Desktop for NoDesktop {
        fn copy(&mut self, _clip: Clip) -> Result<()> {
            Err(Error::app("no clipboard"))
        }

        fn open_url(&mut self, _url: &str) -> Result<()> {
            Err(Error::app("no browser"))
        }
    }

    #[test]
    fn a_failed_copy_of_the_program_warns_and_keeps_the_poll() -> Result<()> {
        let (mut terminal, _receiver) = stream_terminal();
        let mut app = CanopyBuilder::new()
            .configure(|setup| {
                setup.set_desktop(NoDesktop);
                Ok(())
            })
            .build()?;
        terminal
            .copied
            .set_text("text")
            .expect("the slot takes text");
        let next = app.with_root_context(|ctx| terminal.poll(ctx))?;
        assert!(next.is_some(), "a running terminal polls on");
        let notices = app.notices();
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert_eq!(notices[0].message, "copy failed: no clipboard");
        assert_eq!(notices[0].level, NoticeLevel::Warning);
        assert!(notices[0].failure.is_none(), "{notices:?}");
        Ok(())
    }

    #[test]
    fn regression_mouse_reporting_ends_a_selection_drag() -> Result<()> {
        let mut app = CanopyBuilder::new().build()?;
        let (mut terminal, _receiver) = stream_terminal();
        let mut send = |terminal: &mut Terminal, event: input::Event| {
            app.with_root_context(|ctx| terminal.on_event(&event, ctx))
        };
        let feed = |terminal: &Terminal, bytes: &[u8]| {
            terminal
                .session()
                .expect("session")
                .feed_stream_output(bytes)
                .expect("feed output");
        };

        assert_eq!(
            send(&mut terminal, left(mouse::Action::Down, 1, 0))?,
            EventOutcome::Handle
        );
        feed(&terminal, b"\x1b[?1000h");
        assert_eq!(
            send(&mut terminal, left(mouse::Action::Drag, 3, 0))?,
            EventOutcome::Handle,
            "the program takes the drag"
        );
        feed(&terminal, b"\x1b[?1000l");
        assert_eq!(
            send(&mut terminal, left(mouse::Action::Drag, 4, 0))?,
            EventOutcome::Ignore,
            "the interrupted drag left no anchor"
        );
        Ok(())
    }

    #[test]
    fn regression_output_after_the_reported_exit_still_draws() -> Result<()> {
        let (terminal, _receiver) = stream_terminal();
        let mut harness = Harness::builder(TerminalHost(Some(terminal)))
            .size(20, 4)
            .build()?;
        harness.render()?;
        let host = harness.root;
        let node = harness
            .canopy
            .with_root_view(|context| context.children_of(host)[0]);
        // The process exits, and the terminal reports it, before the reader
        // has parsed the process's last output.
        harness.with_widget(node, |terminal: &mut Terminal| {
            terminal.life = match mem::replace(&mut terminal.life, Life::Unmounted) {
                Life::Running(session) => Life::Exited(session),
                life => life,
            };
        });
        // The poll that the running terminal scheduled comes due, finds the
        // exit reported, and schedules no other.
        let mut turns = 0;
        harness.wait_until(Duration::from_secs(5), |_| {
            turns += 1;
            Ok(turns > 1)
        })?;
        // No poll is scheduled, so after the wait's first turn, another runs
        // only when the session wakes the terminal. The output arrives after
        // that first turn, as the reader's would. The wait gives up at its
        // timeout and checks once more, so a check that comes only then means
        // that no wake came.
        let timeout = Duration::from_secs(5);
        let before_timeout = Instant::now() + timeout / 2;
        let mut checks = 0;
        harness.wait_until(timeout, |harness| {
            checks += 1;
            if checks == 1 {
                harness.with_widget(node, |terminal: &mut Terminal| {
                    terminal
                        .session()
                        .expect("session")
                        .feed_stream_output(b"done")
                        .expect("feed output");
                });
                return Ok(false);
            }
            assert!(
                Instant::now() < before_timeout,
                "the session's output woke no turn"
            );
            Ok(harness.tbuf().contains_text("done"))
        })?;
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn a_process_that_prints_and_exits_shows_its_output() -> Result<()> {
        let terminal =
            Terminal::new(TerminalConfig::new().with_program(["sh", "-c", "printf done"]));
        let mut harness = Harness::builder(TerminalHost(Some(terminal)))
            .size(30, 4)
            .build()?;
        harness.wait_until(Duration::from_secs(10), |harness| {
            let exited = harness.with_unique(|terminal: &mut Terminal, _| Ok(terminal.exited()))?;
            Ok(exited && harness.tbuf().contains_text("done"))
        })?;
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn the_exit_message_is_centered_with_the_odd_row_below_it() -> Result<()> {
        let terminal = Terminal::new(TerminalConfig::new().with_program(["sh", "-c", "exit 0"]));
        let mut harness = Harness::builder(TerminalHost(Some(terminal)))
            .size(30, 4)
            .build()?;
        let message = "Process exited (status 0)";
        harness.wait_for_text(Duration::from_secs(10), message);
        assert_eq!(harness.locate(message), Some(geom::Rect::new(2, 1, 25, 1)));
        Ok(())
    }

    #[test]
    fn maps_shift_backtab_to_shift_tab() {
        let key = key::Shift + key::KeyCode::BackTab;
        let mapped = map_key(key).expect("mapped");
        assert_eq!(mapped.code, IttyKeyCode::Tab);
        assert!(mapped.modifiers.contains(IttyModifiers::SHIFT));
    }

    #[test]
    fn double_click_selects_word() {
        let (mut terminal, _receiver) = stream_terminal();
        terminal
            .session_mut()
            .expect("session")
            .set_visible_lines(&["hello world".to_string()])
            .expect("seed lines");

        let point = geom::Point { x: 1, y: 0 };
        let now = Instant::now();
        assert!(terminal.handle_selection_start(point, now));
        assert!(terminal.handle_selection_end());
        assert!(terminal.handle_selection_start(point, now));

        let selected = terminal
            .session()
            .and_then(Session::copy_selection)
            .expect("word selection");
        assert_eq!(selected, "hello");
    }

    #[test]
    fn focus_reports_follow_the_terminal_mode() {
        let (terminal, _receiver) = stream_terminal();
        assert!(!terminal.focus_reporting());
        let session = terminal.session().expect("session");
        session
            .feed_stream_output(b"\x1b[?1004h")
            .expect("enable focus reports");
        assert!(terminal.focus_reporting());
        session
            .feed_stream_output(b"\x1b[?1004l")
            .expect("disable focus reports");
        assert!(!terminal.focus_reporting());
    }

    #[test]
    fn a_program_gets_only_the_mouse_events_that_it_asked_for() {
        let (terminal, _receiver) = stream_terminal();
        for (mode, drags, moves) in [
            ("1000", false, false),
            ("1002", true, false),
            ("1003", true, true),
        ] {
            feed(&terminal, format!("\x1b[?{mode}h").as_bytes());
            let state = terminal.state().expect("state");
            for (action, button, reported) in [
                (mouse::Action::Down, mouse::Button::Left, true),
                (mouse::Action::Up, mouse::Button::Left, true),
                (mouse::Action::ScrollDown, mouse::Button::None, true),
                (mouse::Action::Drag, mouse::Button::Left, drags),
                (mouse::Action::Moved, mouse::Button::None, moves),
            ] {
                let event = mouse::MouseEvent {
                    offset: None,
                    action,
                    button,
                    modifiers: key::Empty,
                    location: geom::PointI32 { x: 4, y: 6 },
                };
                assert_eq!(
                    encode_mouse(&event, &state).is_some(),
                    reported,
                    "{action:?} under mode {mode}"
                );
            }
            feed(&terminal, format!("\x1b[?{mode}l").as_bytes());
        }
    }

    /// Mount `terminal` in 20 columns and 5 rows, with a row below it that has
    /// the focus. Return the harness, the terminal, and that row.
    fn above_a_row(terminal: Terminal) -> Result<(Harness, NodeId, NodeId)> {
        let mut harness = Harness::builder(TerminalHost(Some(terminal)))
            .size(20, 6)
            .build()?;
        let (terminal, below) = harness.with_root_widget_context(|_: &mut TerminalHost, ctx| {
            let host = ctx.node_id();
            let row = Container::new(Layout::row().flex_horizontal(1).fixed_height(1));
            let below = ctx.add_child(host, row.with_focusable(true))?;
            ctx.set_focus(below)?;
            Ok((ctx.children_of(host)[0], NodeId::from(below)))
        })?;
        harness.render()?;
        Ok((harness, terminal, below))
    }

    #[test]
    fn a_selection_drag_goes_on_outside_the_terminal() -> Result<()> {
        // Regression: the terminal lost the pointer at its edge, and a release
        // outside left the drag open, so a drag from elsewhere selected in it.
        use mouse::Action::{Down, Drag, Up};

        let (terminal, _receiver) = stream_terminal();
        let (mut harness, terminal, _) = above_a_row(terminal)?;
        harness.with_widget(terminal, |terminal: &mut Terminal| {
            feed(terminal, b"one two\r\nthree four");
        });
        let mut send = |action, x, y| -> Result<(Option<String>, bool)> {
            harness.mouse(mouse::MouseEvent {
                offset: None,
                action,
                button: mouse::Button::Left,
                modifiers: key::Empty,
                location: geom::PointI32 { x, y },
            })?;
            let selected = harness.with_widget(terminal, |terminal: &mut Terminal| {
                let selected = terminal.session().and_then(Session::copy_selection);
                selected.map(|text| text.trim_end().to_string())
            });
            let holds = harness
                .canopy
                .with_context(terminal, |ctx| Ok(ctx.has_mouse_capture()))?;
            Ok((selected, holds))
        };
        let selects = |text: &str, holds: bool| (Some(text.to_string()), holds);

        assert_eq!(send(Down, 4, 0)?, (None, true));
        assert_eq!(send(Drag, 6, 0)?, selects("two", true));
        assert_eq!(send(Drag, 6, 5)?, selects("two\nthree four", true));
        assert_eq!(send(Up, 6, 5)?, selects("two\nthree four", false));
        assert_eq!(send(Down, 2, 5)?, selects("two\nthree four", false));
        assert_eq!(send(Drag, 2, 0)?, selects("two\nthree four", false));
        Ok(())
    }

    #[test]
    fn only_a_press_takes_the_focus() -> Result<()> {
        let (terminal, _receiver) = stream_terminal();
        let (mut harness, terminal, beside) = above_a_row(terminal)?;
        for (action, button, focus) in [
            (mouse::Action::Moved, mouse::Button::None, beside),
            (mouse::Action::ScrollUp, mouse::Button::None, beside),
            (mouse::Action::Down, mouse::Button::Left, terminal),
        ] {
            harness.mouse(mouse::MouseEvent {
                offset: None,
                action,
                button,
                modifiers: key::Empty,
                location: geom::PointI32 { x: 2, y: 2 },
            })?;
            let focused = harness.canopy.with_root_view(|ctx| ctx.focused_node());
            assert_eq!(focused, Some(focus), "{action:?}");
        }
        Ok(())
    }

    #[test]
    fn mouse_encoding_uses_sgr_when_requested() {
        let (mut terminal, _receiver) = stream_terminal();
        let mut state = terminal.session_mut().expect("session").state();
        state.modes.mouse_report_click = true;
        state.modes.mouse_drag = false;
        state.modes.mouse_motion = false;
        state.modes.mouse_sgr = true;
        let event = mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: geom::PointI32 { x: 4, y: 6 },
        };

        let encoded = encode_mouse(&event, &state).expect("mouse bytes");
        assert_eq!(encoded, b"\x1b[<0;5;7M");
    }
}
