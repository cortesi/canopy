//! The desktop that the application acts on: its clipboard and its browser.
//!
//! A widget copies with `Context::copy` and opens a URL with
//! `Context::open_url`. A [`Desktop`] that the application installs with
//! [`Setup::set_desktop`](crate::Setup::set_desktop) takes both. Without one,
//! the stock service acts for a run loop that draws on a person's terminal,
//! and in every other run the calls go to the [`DesktopLog`]. So a test, a
//! headless run, and a run in a hosted terminal never touch the desktop.

use std::{
    ffi::OsString,
    fmt,
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use arboard::{Clipboard, ImageData};
use rustix::process::setsid;

use crate::{
    core::{canopy::AutomationHandle, notice::NoticePost},
    error::{Error, Result},
};

/// Longest text, in bytes, that goes to the terminal as an OSC 52 write. In
/// base64 it takes 99,992 bytes, and common terminals take a string of 100,000.
const OSC52_LIMIT: usize = 74_994;

/// Most copies, and most URLs, that the [`DesktopLog`] keeps. The oldest is
/// dropped first.
const DESKTOP_LOG_LIMIT: usize = 100;

/// Program that opens a URL in the user's browser or mail program.
const OPENER: &str = if cfg!(target_os = "macos") {
    "/usr/bin/open"
} else {
    "xdg-open"
};

/// How long the end of [`OPENER`] says whether the URL opened. On Linux it can
/// run for as long as the browser that it starts, whose status then says
/// nothing of the URL.
const OPENER_ANSWERS: Duration = Duration::from_secs(10);

/// What starts a URL that opens.
const URL_STARTS: [&str; 3] = ["http://", "https://", "mailto:"];

/// What a copy puts on the clipboard.
#[derive(Clone, PartialEq, Eq)]
pub enum Clip {
    /// Text, as it stands.
    Text(String),
    /// A native file reference. Keep this absolute path available until paste.
    File(PathBuf),
    /// An image, as rows of RGBA pixels, four bytes each.
    Image {
        /// Width in pixels.
        width: u32,
        /// Height in pixels.
        height: u32,
        /// The pixels, row by row from the top left.
        rgba: Vec<u8>,
    },
}

impl Clip {
    /// Return the text of a text clip.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            Self::Image { .. } | Self::File(_) => None,
        }
    }

    /// Reject relative file references and malformed images.
    fn check(&self) -> Result<()> {
        if let Self::File(path) = self
            && !path.is_absolute()
        {
            return Err(Error::Invalid("expected an absolute clipboard path".into()));
        }
        let Self::Image {
            width,
            height,
            rgba,
        } = self
        else {
            return Ok(());
        };
        let bytes = (u64::from(*width) * u64::from(*height)).checked_mul(4);
        if rgba.is_empty() || bytes != Some(rgba.len() as u64) {
            return Err(Error::Invalid(format!(
                "an image of {width}x{height} pixels does not hold {} bytes",
                rgba.len()
            )));
        }
        Ok(())
    }
}

impl fmt::Debug for Clip {
    /// Write an image as its size alone, without its bytes.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(text) => f.debug_tuple("Text").field(text).finish(),
            Self::File(path) => f.debug_tuple("File").field(path).finish(),
            Self::Image { width, height, .. } => write!(f, "Image({width}x{height})"),
        }
    }
}

impl From<&str> for Clip {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

impl From<String> for Clip {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

/// The desktop that the application acts on: its clipboard and its browser.
///
/// The runtime calls it on the UI thread, and the result is the result of the
/// widget's call.
pub trait Desktop {
    /// Put `clip` on the clipboard, in place of what it holds.
    fn copy(&mut self, clip: Clip) -> Result<()>;

    /// Open `url` in the user's browser or mail program.
    fn open_url(&mut self, url: &str) -> Result<()>;
}

/// The calls that no desktop took, oldest first. It keeps the newest 100 copies
/// and the newest 100 URLs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopLog {
    /// What was copied.
    pub copied: Vec<Clip>,
    /// The URLs that were opened.
    pub opened: Vec<String>,
}

/// Add `entry` to one list of the log, and drop the oldest entry of a full one.
fn record<T>(entries: &mut Vec<T>, entry: T) {
    if entries.len() == DESKTOP_LOG_LIMIT {
        entries.remove(0);
    }
    entries.push(entry);
}

/// Fail for a URL of another kind than [`URL_STARTS`], and for one that holds
/// white space or a control character.
fn check_url(url: &str) -> Result<()> {
    let known = URL_STARTS.iter().any(|start| {
        url.get(..start.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(start))
    });
    if known && !url.contains(|c: char| c.is_whitespace() || c.is_control()) {
        Ok(())
    } else {
        Err(Error::Invalid(
            "only http, https, and mailto URLs open".into(),
        ))
    }
}

/// Where the calls of one application go.
enum Target {
    /// To the log, because no terminal of a person is attached.
    Log,
    /// To the stock service.
    Stock(Stock),
    /// To the application's own service, in every run.
    Service(Box<dyn Desktop>),
}

/// The desktop of one application, and the log of the calls that none took.
pub(crate) struct DesktopState {
    /// Where the calls go.
    target: Target,
    /// The calls that went to no desktop.
    log: DesktopLog,
}

impl Default for DesktopState {
    fn default() -> Self {
        Self {
            target: Target::Log,
            log: DesktopLog::default(),
        }
    }
}

impl DesktopState {
    /// Send every call to `service`.
    pub(crate) fn set_service(&mut self, service: Box<dyn Desktop>) {
        self.target = Target::Service(service);
    }

    /// Let the stock service act on the desktop of the person at the
    /// terminal. The application's own service keeps its place.
    ///
    /// A failure that the browser reports later goes to `app` as a notice.
    pub(crate) fn attach(&mut self, app: AutomationHandle) {
        self.attach_system(Box::new(HostSystem::new(OPENER, app)));
    }

    /// Let the stock service act on `system`.
    fn attach_system(&mut self, system: Box<dyn System>) {
        if matches!(self.target, Target::Log) {
            self.target = Target::Stock(Stock {
                system,
                osc52: None,
            });
        }
    }

    /// Copy `clip`. An image whose bytes do not match its size is refused, in
    /// every run.
    pub(crate) fn copy(&mut self, clip: Clip) -> Result<()> {
        clip.check()?;
        match &mut self.target {
            Target::Log => {
                record(&mut self.log.copied, clip);
                Ok(())
            }
            Target::Stock(stock) => stock.copy(clip),
            Target::Service(service) => service.copy(clip),
        }
    }

    /// Open `url`. The log refuses what the stock service refuses, so a
    /// headless run fails where a terminal run does. The application's own
    /// service gets every URL.
    pub(crate) fn open_url(&mut self, url: &str) -> Result<()> {
        match &mut self.target {
            Target::Log => {
                check_url(url)?;
                record(&mut self.log.opened, url.to_owned());
                Ok(())
            }
            Target::Stock(stock) => {
                check_url(url)?;
                stock.system.open_url(url)
            }
            Target::Service(service) => service.open_url(url),
        }
    }

    /// Take the text that waits to go to the terminal as an OSC 52 write.
    pub(crate) fn take_terminal_copy(&mut self) -> Option<String> {
        match &mut self.target {
            Target::Stock(stock) => stock.osc52.take(),
            Target::Log | Target::Service(_) => None,
        }
    }

    /// Return the calls that no desktop took.
    pub(crate) fn log(&self) -> &DesktopLog {
        &self.log
    }
}

/// What the stock service acts on.
trait System {
    /// Put `clip` on the system clipboard.
    fn set_clipboard(&mut self, clip: &Clip) -> Result<()>;

    /// Open `url` in the user's browser or mail program, without a wait for
    /// that program, which gets no part of the terminal of the application.
    fn open_url(&self, url: &str) -> Result<()>;
}

/// The service that acts on the desktop of the person at the terminal.
struct Stock {
    /// The system clipboard and the browser.
    system: Box<dyn System>,
    /// The text of the last copy, if it is to go to the terminal and has not
    /// yet. A clipboard holds one value, so each copy replaces it.
    osc52: Option<String>,
}

impl Stock {
    /// Put `clip` on the clipboard of the system, and leave text that is short
    /// enough for the terminal. Then a failure of the system is no failure.
    fn copy(&mut self, clip: Clip) -> Result<()> {
        // An older text would otherwise land after this copy.
        self.osc52 = None;
        let set = self.system.set_clipboard(&clip);
        match clip {
            Clip::Text(text) if text.len() <= OSC52_LIMIT => {
                // OSC 52 gives no answer, and a host without a display, such
                // as one over SSH, has no clipboard of its own.
                if let Err(error) = set {
                    tracing::debug!(%error, "the system clipboard took no text");
                }
                self.osc52 = Some(text);
                Ok(())
            }
            Clip::Text(_) | Clip::Image { .. } | Clip::File(_) => set,
        }
    }
}

/// The clipboard and the browser of the host that runs the application.
struct HostSystem {
    /// The clipboard, from the first copy on. On X11 its owner serves each
    /// paste, so it stays open.
    clipboard: Option<Clipboard>,
    /// Program that opens the URL that is its one argument.
    opener: OsString,
    /// Application that hears of a program that fails.
    app: AutomationHandle,
}

impl HostSystem {
    /// Return the system of this host, whose `opener` opens URLs for `app`.
    fn new(opener: impl Into<OsString>, app: AutomationHandle) -> Self {
        Self {
            clipboard: None,
            opener: opener.into(),
            app,
        }
    }
}

impl System for HostSystem {
    fn set_clipboard(&mut self, clip: &Clip) -> Result<()> {
        // A clipboard that fails is dropped, and the next copy opens another.
        let mut clipboard = match self.clipboard.take() {
            Some(clipboard) => clipboard,
            None => Clipboard::new().map_err(Error::app)?,
        };
        match clip {
            Clip::Text(text) => clipboard.set_text(text),
            Clip::File(path) => clipboard.set().file_list(&[path]),
            Clip::Image {
                width,
                height,
                rgba,
            } => clipboard.set_image(ImageData {
                width: *width as usize,
                height: *height as usize,
                bytes: rgba.into(),
            }),
        }
        .map_err(Error::app)?;
        self.clipboard = Some(clipboard);
        Ok(())
    }

    fn open_url(&self, url: &str) -> Result<()> {
        let program = self.opener.display().to_string();
        let mut command = Command::new(&self.opener);
        command
            .arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: the closure runs in the child between the fork and the exec,
        // where only async-signal-safe work is sound. It makes one system call,
        // allocates nothing, and takes no lock.
        unsafe {
            command.pre_exec(|| {
                setsid()?;
                Ok(())
            });
        }
        let mut child = command
            .spawn()
            .map_err(|error| Error::app(format!("cannot start {program}: {error}")))?;
        let app = self.app.clone();
        let started = Instant::now();
        let watcher = thread::Builder::new()
            .name("canopy-open-url".into())
            .spawn(move || {
                let failure = match child.wait() {
                    Ok(status) if status.success() => return,
                    Ok(status) => format!("{program} did not open the link: {status}"),
                    Err(error) => format!("{program} did not open the link: {error}"),
                };
                if started.elapsed() > OPENER_ANSWERS {
                    return;
                }
                let post = NoticePost::error(failure);
                if let Err(error) = app.submit(Box::new(|canopy| canopy.notify(post))) {
                    tracing::debug!(%error, "no notice of a link that did not open");
                }
            });
        // The link opens all the same, and only a failure stays unknown.
        if let Err(error) = watcher {
            tracing::debug!(%error, "nothing waits for the program that opens a link");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, fs, os::unix::fs::PermissionsExt, path::Path, rc::Rc};

    use rustix::process::{Pid, getsid, test_kill_process};
    use tempfile::TempDir;

    use super::*;
    use crate::{
        Canopy, CanopyBuilder, Context,
        commands::ArgValue,
        geom::Size,
        input::{Event, key},
        runtime::{NoticeLevel, TurnInput},
        testing::harness::Harness,
        widget::Widget,
    };

    /// A desktop that records the calls it takes, and refuses each while
    /// `refuses` is set.
    #[derive(Clone, Default)]
    struct FakeDesktop(Rc<RefCell<Fake>>);

    /// What a [`FakeDesktop`] saw, and how it answers.
    #[derive(Default)]
    struct Fake {
        /// The calls it took or refused.
        seen: DesktopLog,
        /// Whether it refuses each call.
        refuses: bool,
    }

    impl FakeDesktop {
        /// Record one call, and answer it.
        fn answer(&self, record: impl FnOnce(&mut DesktopLog)) -> Result<()> {
            let mut fake = self.0.borrow_mut();
            record(&mut fake.seen);
            if fake.refuses {
                return Err(Error::app("the desktop refused"));
            }
            Ok(())
        }
    }

    impl Desktop for FakeDesktop {
        fn copy(&mut self, clip: Clip) -> Result<()> {
            self.answer(|seen| seen.copied.push(clip))
        }

        fn open_url(&mut self, url: &str) -> Result<()> {
            self.answer(|seen| seen.opened.push(url.to_owned()))
        }
    }

    impl System for FakeDesktop {
        fn set_clipboard(&mut self, clip: &Clip) -> Result<()> {
            self.answer(|seen| seen.copied.push(clip.clone()))
        }

        fn open_url(&self, url: &str) -> Result<()> {
            self.answer(|seen| seen.opened.push(url.to_owned()))
        }
    }

    /// Longest wait for the program that stands in for the browser.
    const PATIENCE: Duration = Duration::from_secs(20);

    /// A script that stands in for the program that opens a URL. It writes its
    /// process, its argument, and each standard stream that is not the null
    /// device. Then it runs until the test releases it, or gives up, and ends
    /// with the status that the test gave.
    const OPENER_SCRIPT: &str = r#"#!/bin/sh
streams=""
for fd in 0 1 2; do
    [ /dev/fd/$fd -ef /dev/null ] || streams="$streams $fd"
done
printf '%s\n%s\n%s\n' "$$" "$1" "$streams" > "$0.new"
mv "$0.new" "$0.seen"
tries=0
while [ ! -e "$0.status" ] && [ "$tries" -lt 300 ]; do
    sleep 0.02
    tries=$((tries + 1))
done
touch "$0.ended"
read -r status < "$0.status"
exit "$status"
"#;

    /// Poll `read` until it returns a value.
    fn wait_for<T>(what: &str, mut read: impl FnMut() -> Option<T>) -> T {
        let started = Instant::now();
        loop {
            if let Some(value) = read() {
                return value;
            }
            assert!(started.elapsed() < PATIENCE, "no {what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Build an application whose links open with the script, and return the
    /// directory that holds the script, and its path.
    fn opening() -> Result<(Harness, TempDir, String)> {
        let dir = tempfile::tempdir().map_err(Error::app)?;
        let script = dir.path().join("opener");
        fs::write(&script, OPENER_SCRIPT).map_err(Error::app)?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).map_err(Error::app)?;
        let mut harness = Harness::from_canopy(CanopyBuilder::new().build()?, Size::new(40, 5))?;
        let app = harness.canopy.automation_handle();
        let system = HostSystem::new(&script, app);
        harness.canopy.core.desktop.attach_system(Box::new(system));
        let script = script.to_str().expect("a UTF-8 path").to_owned();
        Ok((harness, dir, script))
    }

    /// Open `url` with the script, and return its process and its streams that
    /// are not the null device, while it still runs.
    fn open(harness: &mut Harness, script: &str, url: &str) -> Result<(Pid, String)> {
        harness.canopy.with_root_context(|ctx| ctx.open_url(url))?;
        let ended = format!("{script}.ended");
        assert!(!Path::new(&ended).exists(), "the call waited for the end");
        let seen = wait_for("start", || {
            fs::read_to_string(format!("{script}.seen")).ok()
        });
        let lines: Vec<_> = seen.lines().collect();
        assert_eq!(lines[1], url);
        let pid = lines[0].parse().ok().and_then(Pid::from_raw);
        Ok((pid.expect("a process"), lines[2].to_owned()))
    }

    #[test]
    fn a_link_opens_apart_from_the_run_loop_and_its_terminal() -> Result<()> {
        let (mut harness, _dir, script) = opening()?;
        let (pid, streams) = open(&mut harness, &script, "https://example.com/a?b=c&d=$e#f")?;
        assert_eq!(streams, "", "no stream is that of the application");
        let session = getsid(Some(pid)).map_err(Error::app)?;
        assert_eq!(session, pid, "it leads a session, which has no terminal");
        assert_ne!(Ok(session), getsid(None));
        // Once it ends, the application lets go of its process.
        fs::write(format!("{script}.status"), "0\n").map_err(Error::app)?;
        wait_for("end", || test_kill_process(pid).err());
        harness.render()?;
        assert_eq!(harness.canopy.notices(), []);
        Ok(())
    }

    #[test]
    fn a_link_that_does_not_open_is_an_error_or_a_notice() -> Result<()> {
        let (mut harness, _dir, script) = opening()?;
        open(&mut harness, &script, "https://example.com")?;
        fs::write(format!("{script}.status"), "3\n").map_err(Error::app)?;
        harness.wait_for_notice(PATIENCE, "exit status: 3");
        let [notice] = harness.canopy.notices() else {
            panic!("one notice: {:?}", harness.canopy.notices());
        };
        assert_eq!(notice.level, NoticeLevel::Error);

        let app = harness.canopy.automation_handle();
        let system = HostSystem::new("canopy-no-such-program", app);
        let error = system.open_url("https://example.com").unwrap_err();
        assert!(
            error.to_string().contains("canopy-no-such-program"),
            "{error}"
        );
        Ok(())
    }

    /// Return an image of `width` by `height` pixels that holds `bytes` bytes.
    fn image(width: u32, height: u32, bytes: usize) -> Clip {
        Clip::Image {
            width,
            height,
            rgba: vec![7; bytes],
        }
    }

    /// Build an application whose stock service acts on a fake system.
    fn attached() -> Result<(Canopy, FakeDesktop)> {
        let system = FakeDesktop::default();
        let mut canopy = CanopyBuilder::new().build()?;
        canopy.core.desktop.attach_system(Box::new(system.clone()));
        Ok((canopy, system))
    }

    #[test]
    fn a_run_without_a_terminal_logs_its_calls_in_order() -> Result<()> {
        let mut canopy = CanopyBuilder::new().build()?;
        canopy.with_root_context(|ctx| {
            ctx.copy("one")?;
            ctx.open_url("https://example.com/a?b=c#d")?;
            ctx.copy(image(2, 1, 8))?;
            ctx.copy(String::new())?;
            ctx.open_url("HTTP://EXAMPLE.COM")?;
            ctx.open_url("mailto:a@b")
        })?;
        let log = canopy.desktop_log();
        assert_eq!(log.copied, ["one".into(), image(2, 1, 8), "".into()]);
        assert_eq!(
            log.opened,
            [
                "https://example.com/a?b=c#d",
                "HTTP://EXAMPLE.COM",
                "mailto:a@b"
            ]
        );
        assert_eq!(format!("{:?}", log.copied[1]), "Image(2x1)");
        assert_eq!(log.copied[1].text(), None);
        assert_eq!(log.copied[0].text(), Some("one"));
        assert_eq!(canopy.core.desktop.take_terminal_copy(), None);
        Ok(())
    }

    #[test]
    fn the_log_keeps_the_newest_calls() -> Result<()> {
        let mut canopy = CanopyBuilder::new().build()?;
        canopy.with_root_context(|ctx| {
            for index in 0..DESKTOP_LOG_LIMIT + 3 {
                ctx.copy(index.to_string())?;
            }
            for index in 0..=DESKTOP_LOG_LIMIT {
                ctx.open_url(&format!("https://example.com/{index}"))?;
            }
            Ok(())
        })?;
        let log = canopy.desktop_log();
        assert_eq!(log.copied.len(), DESKTOP_LOG_LIMIT);
        assert_eq!(log.copied[0], "3".into(), "the oldest drop first");
        assert_eq!(log.opened.len(), DESKTOP_LOG_LIMIT);
        assert_eq!(log.opened[0], "https://example.com/1");
        Ok(())
    }

    #[test]
    fn file_copy_replaces_pending_text_without_sending_a_terminal_path() -> Result<()> {
        let (mut canopy, system) = attached()?;
        let file = Clip::File("/tmp/flight report.pdf".into());
        canopy.with_root_context(|ctx| {
            ctx.copy("notes")?;
            assert!(ctx.copy(Clip::File("relative".into())).is_err());
            ctx.copy(file.clone())
        })?;
        assert_eq!(system.0.borrow().seen.copied, ["notes".into(), file]);
        assert!(canopy.core.desktop.take_terminal_copy().is_none());
        Ok(())
    }

    #[test]
    fn a_script_reads_the_log() -> Result<()> {
        let mut canopy = CanopyBuilder::new().build()?;
        canopy.with_root_context(|ctx| {
            ctx.copy("one\ttwo\n")?;
            ctx.copy(image(3, 2, 24))?;
            ctx.copy(Clip::File("/private/tmp/report.pdf".into()))?;
            ctx.open_url("https://example.com")
        })?;
        let value = canopy.eval_script(
            "local log = canopy.desktop_log()
             return table.concat(log.copied, '|') .. '|' .. table.concat(log.opened, '|')",
        )?;
        assert_eq!(
            value,
            ArgValue::String("one\ttwo\n|image 3x2|file|https://example.com".into())
        );
        Ok(())
    }

    #[test]
    fn a_url_of_another_kind_and_a_malformed_image_are_refused() -> Result<()> {
        let (mut with_terminal, system) = attached()?;
        let mut without = CanopyBuilder::new().build()?;
        for canopy in [&mut with_terminal, &mut without] {
            canopy.with_root_context(|ctx| {
                for url in [
                    "",
                    "file:///etc/passwd",
                    "javascript:alert(1)",
                    "example.com",
                    "https:/example.com",
                    "https://example.com/\nx",
                    "https://example.com/a b",
                    "https://example.com/\u{7}",
                ] {
                    let refused = ctx.open_url(url);
                    assert!(matches!(refused, Err(Error::Invalid(_))), "{url:?}");
                }
                for clip in [
                    image(2, 2, 15),
                    image(2, 2, 17),
                    image(0, 4, 0),
                    image(4, 0, 0),
                    image(u32::MAX, u32::MAX, 4),
                ] {
                    let label = format!("{clip:?}");
                    let refused = ctx.copy(clip);
                    assert!(matches!(refused, Err(Error::Invalid(_))), "{label}");
                }
                Ok(())
            })?;
            assert_eq!(canopy.desktop_log(), &DesktopLog::default());
        }
        assert_eq!(system.0.borrow().seen, DesktopLog::default());
        Ok(())
    }

    #[test]
    fn a_copy_outlives_the_edit_that_rolls_back() -> Result<()> {
        let mut canopy = CanopyBuilder::new().build()?;
        let edit: Result<()> = canopy.with_root_context(|ctx| {
            ctx.edit_structure(|ctx| {
                ctx.copy("kept")?;
                Err(Error::Invalid("roll back".into()))
            })
        });
        assert!(edit.is_err());
        assert_eq!(canopy.desktop_log().copied, ["kept".into()]);
        Ok(())
    }

    #[test]
    fn an_installed_service_takes_every_call() -> Result<()> {
        let service = FakeDesktop::default();
        let installed = service.clone();
        let mut canopy = CanopyBuilder::new()
            .configure(move |setup| {
                setup.set_desktop(installed);
                Ok(())
            })
            .build()?;
        // A terminal does not take the calls from the service.
        let system = FakeDesktop::default();
        canopy.core.desktop.attach_system(Box::new(system.clone()));
        canopy.with_root_context(|ctx| {
            ctx.copy("text")?;
            // The service decides which URLs it takes.
            ctx.open_url("app:item/7")?;
            assert!(matches!(ctx.copy(image(1, 1, 3)), Err(Error::Invalid(_))));
            Ok(())
        })?;
        assert_eq!(
            service.0.borrow().seen,
            DesktopLog {
                copied: vec!["text".into()],
                opened: vec!["app:item/7".into()],
            }
        );
        service.0.borrow_mut().refuses = true;
        canopy.with_root_context(|ctx| {
            let refused = ctx.copy("text").unwrap_err();
            assert_eq!(refused.to_string(), "the desktop refused");
            assert!(ctx.open_url("https://example.com").is_err());
            Ok(())
        })?;
        assert_eq!(canopy.desktop_log(), &DesktopLog::default());
        assert_eq!(system.0.borrow().seen, DesktopLog::default());
        assert_eq!(canopy.core.desktop.take_terminal_copy(), None);
        Ok(())
    }

    #[test]
    fn the_last_copy_alone_waits_for_the_terminal() -> Result<()> {
        let (mut canopy, system) = attached()?;
        let copy = |canopy: &mut Canopy, clip: Clip| {
            canopy.with_root_context(|ctx| ctx.copy(clip))?;
            Ok::<_, Error>(canopy.core.desktop.take_terminal_copy())
        };
        let longest = "x".repeat(OSC52_LIMIT);
        for text in ["short", "", &longest] {
            assert_eq!(copy(&mut canopy, text.into())?.as_deref(), Some(text));
        }
        // A copy that the terminal does not take clears an older one, which
        // would otherwise land after it.
        let too_long = Clip::from("x".repeat(OSC52_LIMIT + 1));
        for clip in [too_long, image(1, 1, 4)] {
            canopy.with_root_context(|ctx| ctx.copy("older"))?;
            assert_eq!(copy(&mut canopy, clip)?, None);
        }
        canopy.with_root_context(|ctx| {
            ctx.copy("older")?;
            ctx.copy("newer")
        })?;
        let waiting = canopy.core.desktop.take_terminal_copy();
        assert_eq!(waiting.as_deref(), Some("newer"));
        assert_eq!(canopy.core.desktop.take_terminal_copy(), None);
        assert_eq!(system.0.borrow().seen.copied.len(), 9);
        assert_eq!(canopy.desktop_log(), &DesktopLog::default());
        Ok(())
    }

    #[test]
    fn a_failed_system_clipboard_matters_when_the_terminal_takes_no_copy() -> Result<()> {
        let (mut canopy, system) = attached()?;
        system.0.borrow_mut().refuses = true;
        canopy.with_root_context(|ctx| {
            ctx.copy("short")?;
            for clip in [Clip::from("x".repeat(OSC52_LIMIT + 1)), image(1, 1, 4)] {
                let refused = ctx.copy(clip);
                assert!(matches!(refused, Err(Error::App(_))), "{refused:?}");
            }
            let refused = ctx.open_url("https://example.com");
            assert!(matches!(refused, Err(Error::App(_))), "{refused:?}");
            Ok(())
        })?;
        assert_eq!(
            canopy.core.desktop.take_terminal_copy(),
            None,
            "a copy that failed still replaces the older text"
        );
        Ok(())
    }

    /// Copies its name and exits on any key.
    struct CopyAndExit;

    impl Widget for CopyAndExit {
        fn accept_focus(&self, _ctx: &dyn crate::ViewContext) -> bool {
            true
        }

        fn accepts_key(&self, _key: key::Key, _ctx: &dyn crate::ViewContext) -> bool {
            true
        }

        fn on_key(&mut self, _key: key::Key, ctx: &mut dyn Context) -> Result<()> {
            ctx.copy("last words")?;
            ctx.exit(3);
            Ok(())
        }
    }

    #[test]
    fn a_turn_that_copies_and_exits_leaves_its_text() -> Result<()> {
        let (mut canopy, _system) = attached()?;
        canopy.replace_root(CopyAndExit)?;
        canopy.set_screen_size(Size::new(8, 2))?;
        canopy.turn(TurnInput::Prepare)?;
        let outcome = canopy.turn(TurnInput::Events(vec![Event::Key('q'.into())]))?;
        assert_eq!(outcome.exit_code, Some(3));
        assert_eq!(
            canopy.core.desktop.take_terminal_copy().as_deref(),
            Some("last words")
        );
        Ok(())
    }
}
