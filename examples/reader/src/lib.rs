#![deny(unsafe_code)]
//! A Markdown file in a reader, which follows its links to other files.
//!
//! The crate shows what a host of [`Markdown`] does: it supplies the text,
//! takes the links that name documents of its own, and answers them.

use std::{
    fs, mem,
    path::{Path, PathBuf},
    time::Duration,
};

use canopy::{
    Canopy, CanopyBuilder, Context, Register, Setup, Widget, derive_commands,
    error::{Error, Result},
    layout::Layout,
    runtime::PollLifetime,
};
use canopy_markdown::{
    DocumentInput, Markdown, MarkdownOptions,
    host::{EventKind, FollowRequest, ReaderEvent, ReaderEvents, Reply},
};
use canopy_mcp::{AppFactory, AppMetadata, ConfigHome, Error as McpError, ResetPolicy, UserConfig};
use canopy_widgets::{Root, view_search::Keep};

/// Name of the application, which its configuration home is named after.
pub const APP: &str = "reader";

/// Default configuration, which binds the default keys. The user's `init.luau`
/// runs it as `canopy.default_config()`, and it runs alone without that file.
pub const DEFAULT_CONFIG: &str = include_str!("default_config.luau");

canopy::slot!(Document: Markdown);

/// A Markdown file, and the files that led to it.
pub struct Reader {
    /// The file that shows.
    file: PathBuf,
    /// The files that a link led away from, latest last.
    left: Vec<PathBuf>,
    /// The heading to go to once the text shows.
    anchor: Option<String>,
    /// The links that the user followed.
    events: Option<ReaderEvents>,
}

#[derive_commands]
impl Reader {
    /// Show `file`, which the widget reads as it mounts.
    pub fn new(file: PathBuf) -> Self {
        Self {
            file,
            left: Vec::new(),
            anchor: None,
            events: None,
        }
    }

    /// Return to the file that the last link led away from.
    #[command]
    pub fn back(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if let Some(file) = self.left.last().cloned() {
            self.show(ctx, file, None)?;
            self.left.pop();
        }
        Ok(())
    }

    /// Show `file` at `anchor`, and return the file that showed before. A file
    /// that cannot be read changes nothing.
    fn show(
        &mut self,
        ctx: &mut dyn Context,
        file: PathBuf,
        anchor: Option<String>,
    ) -> Result<PathBuf> {
        let text = DocumentInput::Complete(read(&file)?);
        ctx.with_slot::<Document, _>(ctx.node_id(), |reader, ctx| {
            reader.replace(ctx, text, Keep::Nothing)
        })?;
        self.anchor = anchor;
        Ok(mem::replace(&mut self.file, file))
    }

    /// Show the file that a link names, or say why it does not show. Return
    /// whether it does.
    fn follow(&mut self, ctx: &mut dyn Context, request: FollowRequest) -> Result<bool> {
        let directory = self.file.parent().unwrap_or(Path::new(""));
        let file = directory.join(request.link.path);
        let reply = if file.is_file() {
            match self.show(ctx, file, request.link.fragment) {
                Ok(before) => {
                    self.left.push(before);
                    // The request went with the text that held the link.
                    return Ok(true);
                }
                Err(error) => Reply::Failed(error.to_string()),
            }
        } else {
            Reply::Missing
        };
        ctx.with_slot::<Document, _>(ctx.node_id(), |reader, ctx| {
            reader.reply(ctx, request.id, reply)
        })?;
        Ok(false)
    }
}

/// Return the text of `file`.
fn read(file: &Path) -> Result<String> {
    fs::read_to_string(file)
        .map_err(|error| Error::app(format!("cannot read {}: {error}", file.display())))
}

impl Widget for Reader {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        let options = MarkdownOptions {
            follow_links: true,
            ..MarkdownOptions::default()
        };
        let mut reader = Markdown::new(read(&self.file)?, options)?;
        let wake = ctx.wake_handle(PollLifetime::Node)?;
        self.events = Some(reader.serve(&[EventKind::Follow], wake));
        ctx.add_slot::<Document>(ctx.node_id(), reader)?;
        Ok(())
    }

    fn poll(&mut self, ctx: &mut dyn Context) -> Result<Option<Duration>> {
        let events = self.events.as_ref().map(ReaderEvents::take);
        for event in events.into_iter().flatten() {
            // The links after one that shows a file belong to the text before.
            if let ReaderEvent::Follow(request) = event
                && self.follow(ctx, request)?
            {
                break;
            }
        }
        // The reader also wakes its host when a text shows.
        let anchor = &mut self.anchor;
        ctx.with_slot::<Document, _>(ctx.node_id(), |reader, ctx| {
            if reader.ready()
                && let Some(anchor) = anchor.take()
            {
                reader.reveal_anchor(ctx, &anchor)?;
            }
            Ok(())
        })?;
        Ok(None)
    }
}

impl Register for Reader {
    fn register(setup: &mut Setup) -> Result<()> {
        Markdown::register(setup)?;
        setup.add_commands::<Self>()
    }
}

/// Start the application, with the user configuration of `home`.
fn builder(home: Option<&ConfigHome>) -> CanopyBuilder {
    CanopyBuilder::new()
        .configure(|setup| {
            Root::register(setup)?;
            Reader::register(setup)
        })
        .user_config(home, DEFAULT_CONFIG)
}

/// Create the application without a file, to print its script API.
pub fn api_app() -> Result<Canopy> {
    builder(None).build()
}

/// Create the application over `file`. A `home` holding `init.luau` is mounted
/// as the user's configuration, and otherwise [`DEFAULT_CONFIG`] runs alone.
/// Fails when the file cannot be read.
pub fn create_app(file: PathBuf, home: Option<&ConfigHome>) -> Result<Canopy> {
    builder(home)
        .assemble(move |canopy| {
            Root::new().install(canopy, Reader::new(file))?;
            Ok(())
        })
        .build()
}

/// Return the factory that builds the application for each run, over `file` and
/// with the user configuration of `home`.
///
/// The application writes no file, so each run is independent of the others,
/// and the factory declares [`ResetPolicy::Isolated`].
pub fn factory(file: PathBuf, home: Option<ConfigHome>) -> AppFactory {
    AppFactory::new(
        AppMetadata {
            app: APP.into(),
            reset: ResetPolicy::Isolated,
        },
        move || create_app(file.clone(), home.as_ref()).map_err(McpError::app),
    )
}

#[cfg(test)]
mod tests {
    use canopy::{geom::Size, testing::harness::Harness};

    use super::*;

    /// The page `name` of the example.
    fn page(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("pages")
            .join(name)
    }

    /// Wait until `text` shows.
    fn wait(harness: &mut Harness, text: &str) -> Result<()> {
        harness.wait_until(Duration::from_secs(5), |harness| {
            Ok(harness.tbuf().contains_text(text))
        })
    }

    #[test]
    fn a_link_to_a_heading_of_another_page_shows_the_heading() -> Result<()> {
        let canopy = create_app(page("index.md"), None)?;
        let mut harness = Harness::from_canopy(canopy, Size::new(60, 10))?;
        wait(&mut harness, "This page shows in")?;
        harness.script(r#"for _, key in { "Tab", "Tab", "Enter" } do canopy.send_key(key) end"#)?;
        wait(&mut harness, "A link can name a heading")?;
        assert!(
            !harness.tbuf().contains_text("A link to another file"),
            "{}",
            harness.screen()
        );
        Ok(())
    }

    #[test]
    fn a_page_that_cannot_be_read_keeps_its_place_in_the_history() -> Result<()> {
        let directory = tempfile::tempdir().expect("a directory");
        let first = directory.path().join("first.md");
        let write = |name: &str, text: &str| {
            fs::write(directory.path().join(name), text).expect("a written page");
        };
        write("first.md", "The first [page](second.md).\n");
        write("second.md", "The second page.\n");

        let mut harness =
            Harness::from_canopy(create_app(first.clone(), None)?, Size::new(60, 10))?;
        wait(&mut harness, "The first page.")?;
        harness.script(r#"for _, key in { "Tab", "Enter" } do canopy.send_key(key) end"#)?;
        wait(&mut harness, "The second page.")?;

        fs::remove_file(&first).expect("a removed page");
        let back = "canopy.run(command.reader.back())";
        assert!(harness.script(back).is_err(), "the page is gone");
        write("first.md", "The first page returns.\n");
        harness.script(back)?;
        wait(&mut harness, "The first page returns.")
    }

    #[test]
    fn a_link_to_a_page_that_cannot_be_read_says_why_and_the_page_stays() -> Result<()> {
        let directory = tempfile::tempdir().expect("a directory");
        let write = |name: &str, text: &[u8]| {
            fs::write(directory.path().join(name), text).expect("a written page");
        };
        write(
            "first.md",
            b"The [first](broken.md) and the [second](second.md).\n",
        );
        write("broken.md", b"Not \xff text.\n");
        write("second.md", b"The second page.\n");

        let app = create_app(directory.path().join("first.md"), None)?;
        let mut harness = Harness::from_canopy(app, Size::new(60, 20))?;
        wait(&mut harness, "The first and the second.")?;
        harness.script(r#"for _, key in { "Tab", "Enter" } do canopy.send_key(key) end"#)?;
        wait(&mut harness, "cannot read")?;
        assert!(
            harness.tbuf().contains_text("The first and the second."),
            "{}",
            harness.screen()
        );

        harness.script(r#"for _, key in { "Tab", "Enter" } do canopy.send_key(key) end"#)?;
        wait(&mut harness, "The second page.")?;
        harness.script("canopy.run(command.reader.back())")?;
        wait(&mut harness, "The first and the second.")
    }

    #[test]
    fn a_file_that_cannot_be_read_stops_the_start() {
        let error = create_app(page("nowhere.md"), None)
            .err()
            .expect("an error");
        assert!(error.to_string().contains("cannot read"), "{error}");
    }
}
