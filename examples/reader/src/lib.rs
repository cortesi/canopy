#![deny(unsafe_code)]
//! A Markdown file in a reader, which follows its links to other files.
//!
//! The crate shows what a host of [`Markdown`] does: it supplies the text,
//! takes the links that name documents of its own, and answers them.

use std::{
    fs, io, mem,
    path::{Path, PathBuf},
    result::Result as StdResult,
    sync::Arc,
    time::Duration,
};

use canopy::{
    Canopy, CanopyBuilder, Context, Register, Setup, Widget, derive_commands,
    error::{Error, Result},
    geom::Size,
    layout::Layout,
    runtime::PollLifetime,
};
use canopy_markdown::{
    DocumentInput, Markdown, MarkdownOptions,
    host::{
        EventKind, FollowRequest, ReaderEvent, ReaderEvents, Reply, ResourceKind, ResourceRequest,
    },
};
use canopy_mcp::{AppFactory, AppMetadata, ConfigHome, Error as McpError, ResetPolicy, UserConfig};
use canopy_widgets::{Root, read_preview, view_search::Keep};

/// Largest encoded image file read automatically for inline Markdown embeds.
const MAX_IMAGE_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Largest embedded Markdown note read automatically.
const MAX_NOTE_FILE_BYTES: u64 = 256 * 1024;
/// Maximum edge in pixels for decoded inline Markdown image previews.
const IMAGE_PREVIEW_EDGE: u32 = 1024;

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
    /// Canonical directory that confines automatic resource loads.
    root: Option<PathBuf>,
    /// The files that a link led away from, latest last.
    left: Vec<PathBuf>,
    /// The heading to go to once the text shows.
    anchor: Option<String>,
    /// The links and resources that the reader asks for.
    events: Option<ReaderEvents>,
}

#[derive_commands]
impl Reader {
    /// Show `file`, which the widget reads as it mounts.
    pub fn new(file: PathBuf) -> Self {
        let root = canonical_directory(&file);
        Self {
            file,
            root,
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

    /// Answer a document resource request relative to the active file, bounded
    /// to the initial document root.
    fn resource(&self, ctx: &mut dyn Context, request: &ResourceRequest) -> Result<()> {
        let reply = match self.resolve_resource(request) {
            Ok(path) => load_resource(&path, request.kind),
            Err(reply) => reply,
        };
        ctx.with_slot::<Document, _>(ctx.node_id(), |reader, ctx| {
            reader.reply(ctx, request.id, reply)
        })
    }

    /// Resolve a resource target relative to the current file and verify it
    /// stays inside [`Self::root`].
    fn resolve_resource(&self, request: &ResourceRequest) -> StdResult<PathBuf, Reply> {
        let directory = self
            .file
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut candidate = directory.join(&request.target.path);
        let canonical = match fs::canonicalize(&candidate) {
            Ok(path) => path,
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    && request.kind != ResourceKind::Image
                    && request.target.wiki
                    && candidate.extension().is_none() =>
            {
                candidate.set_extension("md");
                match fs::canonicalize(&candidate) {
                    Ok(path) => path,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        return Err(Reply::Missing);
                    }
                    Err(err) => return Err(Reply::Failed(err.to_string())),
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(Reply::Missing),
            Err(error) => return Err(Reply::Failed(error.to_string())),
        };
        if let Some(root) = &self.root
            && !canonical.starts_with(root)
        {
            return Err(Reply::Refused("outside the document root".into()));
        }
        if !canonical.is_file() {
            return Err(Reply::Missing);
        }
        Ok(canonical)
    }
}

/// Canonicalize the parent directory of `file`, falling back to `.` for bare
/// filenames.
fn canonical_directory(file: &Path) -> Option<PathBuf> {
    let dir = file
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::canonicalize(dir).ok()
}

/// Load a validated local resource path according to `kind`.
fn load_resource(path: &Path, kind: ResourceKind) -> Reply {
    match kind {
        ResourceKind::Link => Reply::Found,
        ResourceKind::Note => match fs::metadata(path) {
            Ok(meta) if meta.len() > MAX_NOTE_FILE_BYTES => {
                Reply::Refused("note exceeds size limit".into())
            }
            Ok(_) => match fs::read_to_string(path) {
                Ok(text) => Reply::Text(text),
                Err(error) => Reply::Failed(error.to_string()),
            },
            Err(error) => Reply::Failed(error.to_string()),
        },
        ResourceKind::Image => match fs::metadata(path) {
            Ok(meta) if meta.len() > MAX_IMAGE_FILE_BYTES => {
                Reply::Refused("image exceeds size limit".into())
            }
            Ok(_) => match read_preview(path, Size::new(IMAGE_PREVIEW_EDGE, IMAGE_PREVIEW_EDGE)) {
                Ok(image) => Reply::Image(Arc::new(image)),
                Err(error) => Reply::Failed(error.to_string()),
            },
            Err(error) => Reply::Failed(error.to_string()),
        },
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
        self.events = Some(reader.serve(&[EventKind::Follow, EventKind::Resource], wake));
        ctx.add_slot::<Document>(ctx.node_id(), reader)?;
        Ok(())
    }

    fn poll(&mut self, ctx: &mut dyn Context) -> Result<Option<Duration>> {
        let events = self.events.as_ref().map(ReaderEvents::take);
        for event in events.into_iter().flatten() {
            match event {
                // The links after one that shows a file belong to the text
                // before.
                ReaderEvent::Follow(request) => {
                    if self.follow(ctx, request)? {
                        break;
                    }
                }
                ReaderEvent::Resource(request) => {
                    self.resource(ctx, &request)?;
                }
                ReaderEvent::Edit(_) | ReaderEvent::Jump(_) => {}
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

    #[test]
    fn embedded_images_render_as_kitty_placeholders_and_outside_root_is_refused() -> Result<()> {
        use canopy::render::GraphicsCapabilities;

        let parent = tempfile::tempdir().expect("parent directory");
        let root = parent.path().join("docs");
        fs::create_dir_all(&root).expect("docs directory");
        fs::write(
            parent.path().join("secret.svg"),
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40"><rect width="40" height="40" fill="#ff0000"/></svg>"##,
        )
        .expect("secret svg");
        fs::write(
            root.join("swatch.svg"),
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="60"><rect width="120" height="60" fill="#20a0ff"/></svg>"##,
        )
        .expect("swatch svg");
        let doc = root.join("doc.md");
        fs::write(
            &doc,
            "# Images\n\n![[swatch.svg|120]]\n\n![escape](../secret.svg)\n",
        )
        .expect("markdown doc");

        let mut canopy = create_app(doc, None)?;
        canopy.set_graphics(GraphicsCapabilities {
            kitty_placeholders: true,
            cell_pixels: Some((18, 38)),
        });
        let mut harness = Harness::from_canopy(canopy, Size::new(60, 20))?;
        harness.wait_until(Duration::from_secs(5), |harness| {
            Ok(!harness.buf().graphics().is_empty()
                && harness.tbuf().contains_text("outside the document root"))
        })?;
        let graphics = harness.buf().graphics();
        assert_eq!(graphics.len(), 1);
        assert_eq!((graphics[0].width, graphics[0].height), (120, 60));
        assert_eq!(&graphics[0].rgba[..4], &[0x20, 0xa0, 0xff, 0xff]);
        Ok(())
    }
}
