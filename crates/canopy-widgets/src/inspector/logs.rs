//! Log panel for the inspector widget.

use std::{
    collections::VecDeque,
    io::{Result as IoResult, Write},
    mem,
    result::Result as StdResult,
    str,
    sync::{Arc, Mutex},
    time::Duration,
};

use canopy::{
    Context, Register, Setup, ViewContext, Widget, derive_commands,
    error::{Error, Result},
    geom::Size,
    layout::{CanvasContext, Edges, Layout, MeasureConstraints, Measurement},
    render::Render,
    runtime::{NodeWakeHandle, PollLifetime},
};
use tracing_subscriber::fmt;

use crate::{List, Text};

canopy::slot!(ListSlot: List<Text, u64>);

/// Maximum number of queued or displayed log entries.
const MAX_LOG_ENTRIES: usize = 1_000;
/// Maximum retained UTF-8 bytes per log entry.
const MAX_LOG_ENTRY_BYTES: usize = 4_096;
/// Visible suffix for entries that exceed the byte limit.
const TRUNCATED: &str = " …";
/// Time between two updates of the panel. A frame that writes a record of its
/// own then wakes the panel no more often than this.
const UPDATE_INTERVAL: Duration = Duration::from_millis(100);

/// The records that wait for the panel to show them.
#[derive(Default)]
struct Queue {
    /// The formatted records, oldest first.
    lines: VecDeque<String>,
    /// Wakes the panel at the next record, while the panel waits for one.
    waiting: Option<NodeWakeHandle>,
}

/// Append a bounded formatted record, dropping the oldest queued entry when
/// full, and wake the panel when it waits for one.
fn enqueue_record(queue: &Mutex<Queue>, bytes: &[u8]) {
    let mut prefix = &bytes[..bytes.len().min(MAX_LOG_ENTRY_BYTES)];
    if bytes.len() > prefix.len()
        && let Err(error) = str::from_utf8(prefix)
        && error.error_len().is_none()
    {
        prefix = &prefix[..error.valid_up_to()];
    }
    let mut line = String::from_utf8_lossy(prefix).trim().to_owned();
    if bytes.len() > prefix.len() || line.len() > MAX_LOG_ENTRY_BYTES {
        let mut end = line.len().min(MAX_LOG_ENTRY_BYTES - TRUNCATED.len());
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        line.truncate(end);
        line.push_str(TRUNCATED);
        line.shrink_to_fit();
    }
    let waiting = {
        let mut queue = queue.lock().unwrap();
        if queue.lines.len() == MAX_LOG_ENTRIES {
            queue.lines.pop_front();
        }
        queue.lines.push_back(line);
        queue.waiting.take()
    };
    if let Some(panel) = waiting {
        // A record has no one to tell of a wake that fails: its application is
        // gone.
        drop(panel.wake());
    }
}

/// Log writer that appends to a shared queue.
struct LogWriter {
    /// The queue of the panel.
    queue: Arc<Mutex<Queue>>,
}

impl Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> IoResult<usize> {
        enqueue_record(&self.queue, buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> IoResult<()> {
        Ok(())
    }
}

/// Whether this panel owns the process-wide tracing subscriber.
#[derive(Debug, Clone, PartialEq, Eq)]
enum InstallState {
    /// Installation has not been attempted yet.
    Unattempted,
    /// This panel installed the subscriber and receives events.
    Active,
    /// Another subscriber was already installed, with this reason.
    Unavailable(String),
}

/// Classify the outcome of one subscriber installation attempt.
fn after_install(result: StdResult<(), String>) -> InstallState {
    match result {
        Ok(()) => InstallState::Active,
        Err(message) => InstallState::Unavailable(message),
    }
}

/// Inspector log panel.
///
/// The panel polls only while it shows: a record wakes it, and it then takes
/// the records of [`UPDATE_INTERVAL`] at a time. The records that come while it
/// is hidden wait in the queue, which keeps the newest ones.
pub struct Logs {
    /// Whether this panel owns the tracing subscriber.
    install: InstallState,
    /// The records that the panel does not show yet.
    queue: Arc<Mutex<Queue>>,
    /// Wakes this panel, after it mounts.
    wake: Option<NodeWakeHandle>,
    /// Next stable identity for a displayed log entry.
    next_key: u64,
    /// Why the last update failed, until one succeeds. The top row shows it.
    failure: Option<String>,
}

impl Widget for Logs {
    fn layout(&self) -> Layout {
        let top = u32::from(self.failure.is_some());
        Layout::fill().padding(Edges::new(top, 0, 0, 0))
    }

    fn render(&mut self, rndr: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        rndr.push_layer("logs");
        if let Some(failure) = &self.failure {
            let row = ctx.view().outer_rect_local().line(0);
            rndr.text("error", row, &format!("log update failed: {failure}"))?;
        }
        Ok(())
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        let available_width = c.width.limit().unwrap_or(80);
        c.clamp(Size::new(available_width, 10))
    }

    fn canvas(&self, view: Size, _ctx: &CanvasContext) -> Size {
        view
    }

    fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
        c.add_slot::<ListSlot>(
            c.node_id(),
            List::<Text, u64>::new().with_selection_indicator("list/selected", "█ ", true),
        )?;
        self.wake = Some(c.wake_handle(PollLifetime::Node)?);
        // The panel has a size only while it shows.
        c.observe_layout(c.node_id())
    }

    fn poll(&mut self, c: &mut dyn Context) -> Result<Option<Duration>> {
        if self.install == InstallState::Unattempted {
            let format = fmt::format()
                .with_level(true)
                .with_line_number(true)
                .with_ansi(false)
                .without_time()
                .compact();

            let queue = self.queue.clone();
            let result = tracing_subscriber::fmt()
                .with_writer(move || -> LogWriter {
                    LogWriter {
                        queue: queue.clone(),
                    }
                })
                .event_format(format)
                .try_init()
                .map_err(|error| error.to_string());
            self.install = after_install(result);
            if let InstallState::Unavailable(message) = &self.install {
                enqueue_record(
                    &self.queue,
                    format!("inspector logs unavailable: {message}").as_bytes(),
                );
            }
        }

        if c.view().is_empty() {
            self.queue.lock().unwrap().waiting = None;
            return Ok(None);
        }
        // The panel reports its own failure. An error of the poll would end
        // the application that the panel serves.
        let flushed = self.flush_queue(c);
        let waits = matches!(flushed, Ok(false)) && self.wait_for_record();
        self.failure = flushed.err().map(|error| error.to_string());
        Ok((!waits).then_some(UPDATE_INTERVAL))
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }
}

#[derive_commands]
impl Logs {
    /// Construct a log panel.
    pub(crate) fn new() -> Self {
        Self {
            install: InstallState::Unattempted,
            queue: Arc::default(),
            wake: None,
            next_key: 0,
            failure: None,
        }
    }

    /// Execute a closure with the list widget.
    fn with_list<F, R>(&self, c: &mut dyn Context, f: F) -> Result<R>
    where
        F: FnOnce(&mut List<Text, u64>, &mut dyn Context) -> Result<R>,
    {
        c.with_slot::<ListSlot, _>(c.node_id(), f)
    }

    /// Let the next record wake the panel, and return whether it will. A
    /// record that already waits wakes nothing.
    fn wait_for_record(&self) -> bool {
        let mut queue = self.queue.lock().unwrap();
        if queue.lines.is_empty() {
            queue.waiting.clone_from(&self.wake);
        }
        queue.waiting.is_some()
    }

    /// Move the queued records into the list, and return whether there were
    /// any. A failure leaves them in the queue.
    fn flush_queue(&mut self, c: &mut dyn Context) -> Result<bool> {
        let mut lines = mem::take(&mut self.queue.lock().unwrap().lines);
        if lines.is_empty() {
            return Ok(false);
        }

        let start = self.next_key;
        let result = (|| {
            let end = start
                .checked_add(lines.len() as u64)
                .ok_or_else(|| Error::Internal("inspector log keys exhausted".into()))?;
            self.with_list(c, |list, ctx| {
                let excess = list
                    .len()
                    .saturating_add(lines.len())
                    .saturating_sub(MAX_LOG_ENTRIES);
                let desired: Vec<_> = list
                    .keys()
                    .iter()
                    .copied()
                    .chain(start..end)
                    .skip(excess)
                    .collect();
                list.reconcile(
                    ctx,
                    desired,
                    |key| {
                        let index = key
                            .checked_sub(start)
                            .and_then(|index| usize::try_from(index).ok());
                        let line = index.and_then(|index| lines.get(index)).ok_or_else(|| {
                            Error::Internal("pending inspector log entry is missing".into())
                        })?;
                        Ok(Text::new(line.clone()).with_wrap_width(78))
                    },
                    |_, _, _| Ok(()),
                )?;
                Ok(())
            })?;
            self.next_key = end;
            Ok(true)
        })();
        if result.is_err() {
            // Keep the newest records if writes arrived while reconciliation
            // failed.
            let mut queue = self.queue.lock().unwrap();
            lines.append(&mut queue.lines);
            let excess = lines.len().saturating_sub(MAX_LOG_ENTRIES);
            lines.drain(..excess);
            queue.lines = lines;
        }
        result
    }

    #[command]
    /// Clear all items.
    pub fn clear(&self, c: &mut dyn Context) -> Result<()> {
        self.with_list(c, |list, ctx| {
            list.clear(ctx)?;
            Ok(())
        })
    }

    #[command]
    /// Delete the currently selected item.
    pub fn delete_selected(&self, c: &mut dyn Context) -> Result<()> {
        self.with_list(c, |list, ctx| {
            list.delete_selected(ctx)?;
            Ok(())
        })
    }

    #[command]
    /// Move selection to the first item.
    pub fn select_first(&self, c: &mut dyn Context) -> Result<()> {
        self.with_list(c, |list, ctx| list.select_first(ctx))
    }

    #[command]
    /// Move selection to the last item.
    pub fn select_last(&self, c: &mut dyn Context) -> Result<()> {
        self.with_list(c, |list, ctx| list.select_last(ctx))
    }

    #[command]
    /// Move selection by a signed offset.
    pub fn select_by(&self, c: &mut dyn Context, delta: i32) -> Result<()> {
        self.with_list(c, |list, ctx| list.select_by(ctx, delta))
    }
}

impl Register for Logs {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::Write,
        sync::{Arc, Mutex},
    };

    use canopy::{
        Widget,
        error::Result,
        layout::Layout,
        runtime::TurnInput,
        testing::{ManualClock, harness::Harness},
    };

    use super::{
        InstallState, ListSlot, LogWriter, Logs, Queue, UPDATE_INTERVAL, after_install,
        enqueue_record,
    };
    use crate::{Container, List};

    #[test]
    fn queued_logs_retain_only_the_latest_entries() {
        let queue = Arc::<Mutex<Queue>>::default();
        let mut writer = LogWriter {
            queue: queue.clone(),
        };
        for index in 0..1_005 {
            writer
                .write_all(format!("entry {index}\n").as_bytes())
                .unwrap();
        }
        let lines = &queue.lock().unwrap().lines;
        assert_eq!(lines.len(), 1_000);
        assert_eq!(lines.front().unwrap(), "entry 5");
        assert_eq!(lines.back().unwrap(), "entry 1004");
    }

    #[test]
    fn queued_logs_bound_large_unicode_and_invalid_utf8_entries() {
        for bytes in ["界".repeat(10_000).into_bytes(), vec![0xff; 10_000]] {
            let queue = Arc::<Mutex<Queue>>::default();
            let mut writer = LogWriter {
                queue: queue.clone(),
            };
            assert_eq!(writer.write(&bytes).unwrap(), bytes.len());
            let lines = &queue.lock().unwrap().lines;
            let line = lines.front().unwrap();
            assert!(line.len() <= 4_096);
            assert!(line.ends_with(" …"));
        }
    }

    #[test]
    fn truncation_does_not_turn_a_partial_character_into_a_replacement() {
        let queue = Arc::<Mutex<Queue>>::default();
        let mut writer = LogWriter {
            queue: queue.clone(),
        };
        let line = format!("{}界more", " ".repeat(4_095));
        writer.write_all(line.as_bytes()).unwrap();
        assert_eq!(queue.lock().unwrap().lines.front().unwrap(), " …");
    }

    #[test]
    fn displayed_logs_evict_old_rows_and_preserve_surviving_selection() -> Result<()> {
        let logs = Logs {
            install: InstallState::Active,
            ..Logs::new()
        };
        let mut harness = Harness::builder(logs)
            .register::<Logs>()
            .size(80, 4)
            .build()?;
        harness.with_root_widget_context(|logs: &mut Logs, ctx| {
            let mut writer = LogWriter {
                queue: logs.queue.clone(),
            };
            for index in 0..1_005 {
                writer
                    .write_all(format!("entry {index}").as_bytes())
                    .unwrap();
            }
            logs.flush_queue(ctx)?;
            let selected = logs.with_list(ctx, |list, ctx| {
                assert_eq!(list.len(), 1_000);
                list.select_key(ctx, &500)?;
                Ok(list.selected_item().unwrap())
            })?;
            for index in 1_005..1_015 {
                writer
                    .write_all(format!("entry {index}").as_bytes())
                    .unwrap();
            }
            logs.flush_queue(ctx)?;
            logs.with_list(ctx, |list, _| {
                assert_eq!(list.len(), 1_000);
                assert_eq!(list.keys().first(), Some(&10));
                assert_eq!(list.keys().last(), Some(&1_009));
                assert_eq!(list.selected_key(), Some(&500));
                assert_eq!(list.selected_item(), Some(selected));
                Ok(())
            })
        })?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("entry 15"));
        harness.with_root_widget_context(|logs: &mut Logs, ctx| logs.select_last(ctx))?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("entry 1014"));
        Ok(())
    }

    #[test]
    fn failed_log_updates_keep_pending_entries_for_retry() -> Result<()> {
        let mut harness = Harness::builder(Logs {
            install: InstallState::Active,
            ..Logs::new()
        })
        .register::<Logs>()
        .size(80, 4)
        .build()?;
        harness.with_root_widget_context(|logs: &mut Logs, ctx| {
            let list = ctx.get_slot::<ListSlot>(ctx.node_id())?;
            ctx.remove_subtree(list)?;
            LogWriter {
                queue: logs.queue.clone(),
            }
            .write_all(b"keep this entry")
            .unwrap();
            assert!(logs.flush_queue(ctx).is_err());
            assert_eq!(logs.next_key, 0);
            assert_eq!(
                logs.queue.lock().unwrap().lines.front().map(String::as_str),
                Some("keep this entry")
            );
            ctx.add_slot::<ListSlot>(ctx.node_id(), List::new())?;
            logs.flush_queue(ctx)?;
            assert_eq!(logs.next_key, 1);
            assert!(logs.queue.lock().unwrap().lines.is_empty());
            logs.with_list(ctx, |list, _| {
                assert_eq!(list.keys(), [0]);
                Ok(())
            })
        })
    }

    #[test]
    fn a_failed_update_shows_its_error_until_one_succeeds() -> Result<()> {
        let mut harness = Harness::builder(Logs {
            install: InstallState::Active,
            ..Logs::new()
        })
        .register::<Logs>()
        .size(80, 4)
        .build()?;
        harness.render()?;
        let next = harness.with_root_widget_context(|logs: &mut Logs, ctx| {
            ctx.remove_subtree(ctx.get_slot::<ListSlot>(ctx.node_id())?)?;
            enqueue_record(&logs.queue, b"keep this entry");
            logs.poll(ctx)
        })?;
        assert_eq!(next, Some(UPDATE_INTERVAL), "the panel tries again");
        harness.render()?;
        let lines = harness.tbuf().lines();
        assert!(lines[0].starts_with("log update failed: "), "{lines:?}");

        harness.with_root_widget_context(|logs: &mut Logs, ctx| {
            ctx.add_slot::<ListSlot>(ctx.node_id(), List::new())?;
            logs.poll(ctx)
        })?;
        harness.render()?;
        let lines = harness.tbuf().lines();
        assert_eq!(lines[0].trim(), "keep this entry", "{lines:?}");
        Ok(())
    }

    #[test]
    fn a_hidden_panel_rests_and_a_record_wakes_one_that_shows() -> Result<()> {
        let clock = Arc::new(ManualClock::new());
        let mut harness = Harness::builder(Container::new(Layout::fill()))
            .register::<Logs>()
            .clock(Arc::clone(&clock))
            .size(40, 4)
            .build()?;
        let panel = harness.with_root_widget_context(|_: &mut Container, ctx| {
            ctx.add_child(
                ctx.node_id(),
                Logs {
                    install: InstallState::Active,
                    ..Logs::new()
                },
            )
        })?;
        harness.render()?;
        let queue = harness.with_unique(|logs: &mut Logs, _| Ok(Arc::clone(&logs.queue)))?;
        // Polls the panel until it asks for no more time.
        let settle = |harness: &mut Harness| -> Result<()> {
            clock.advance(UPDATE_INTERVAL)?;
            harness.canopy.turn(TurnInput::Wake)?;
            harness.render()?;
            let next = harness.with_unique(|logs: &mut Logs, ctx| logs.poll(ctx))?;
            assert_eq!(next, None, "a panel with no record waits for one");
            Ok(())
        };
        settle(&mut harness)?;
        enqueue_record(&queue, b"first");
        harness.canopy.turn(TurnInput::Wake)?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("first"), "the record wakes it");

        let hide = |harness: &mut Harness, hidden| {
            harness
                .canopy
                .with_root_context(|ctx| ctx.set_hidden(panel, hidden).map(drop))
        };
        hide(&mut harness, true)?;
        harness.render()?;
        enqueue_record(&queue, b"second");
        let next = harness.with_unique(|logs: &mut Logs, ctx| logs.poll(ctx))?;
        assert_eq!(next, None, "a hidden panel asks for no poll");
        let waits = |queue: &Mutex<Queue>| {
            let queue = queue.lock().unwrap();
            (queue.lines.len(), queue.waiting.is_some())
        };
        assert_eq!(waits(&queue), (1, false), "the record waits for the panel");

        hide(&mut harness, false)?;
        harness.render()?;
        assert!(harness.tbuf().contains_text("second"));
        settle(&mut harness)?;
        assert_eq!(waits(&queue), (0, true));
        Ok(())
    }

    #[test]
    fn a_successful_install_takes_ownership() {
        assert_eq!(after_install(Ok(())), InstallState::Active);
    }

    #[test]
    fn a_failed_install_records_the_reason() {
        assert_eq!(
            after_install(Err("a global subscriber is already set".to_string())),
            InstallState::Unavailable("a global subscriber is already set".to_string())
        );
    }

    #[test]
    fn a_long_log_line_wraps_to_the_wrap_width() -> Result<()> {
        let mut harness = Harness::builder(Logs {
            install: InstallState::Active,
            ..Logs::new()
        })
        .register::<Logs>()
        .size(80, 4)
        .build()?;
        harness.with_root_widget_context(|logs: &mut Logs, ctx| {
            enqueue_record(&logs.queue, "a".repeat(80).as_bytes());
            logs.flush_queue(ctx)
        })?;
        harness.render()?;
        harness.render()?;

        let full = format!("█ {}", "a".repeat(78));
        harness
            .tbuf()
            .assert_matches(&[full.as_str(), "█ aa", "", ""]);
        Ok(())
    }
}
