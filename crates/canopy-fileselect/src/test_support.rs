//! Shared test builders and screen-reading helpers used across this crate's
//! test modules.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use canopy::{
    CanopyBuilder,
    desktop::Clip,
    error::Result,
    geom::Point,
    input::mouse,
    layout::FrameMode,
    runtime::{NodeWakeHandle, PollLifetime},
    style::Color,
    testing::harness::Harness,
};
use tempfile::{TempDir, tempdir};

use crate::FileSelect;

/// Return the copied text, image dimensions or file marker, oldest first.
pub(crate) fn copies(harness: &Harness) -> Vec<String> {
    let copied = &harness.canopy.desktop_log().copied;
    copied
        .iter()
        .map(|clip| match clip {
            Clip::Text(text) => text.clone(),
            Clip::File(_) => "file".to_owned(),
            Clip::Image { width, height, .. } => format!("image:{width}x{height}"),
        })
        .collect()
}

/// Return the newest of [`copies`].
pub(crate) fn last_copy(harness: &Harness) -> Option<String> {
    copies(harness).pop()
}

/// A notes root lookup that finds Obsidian vaults: the nearest ancestor with
/// a `.obsidian` directory.
pub(crate) fn vault_roots() -> crate::NotesRoots {
    Box::new(|path| {
        path.ancestors()
            .find(|dir| dir.join(".obsidian").is_dir())
            .map(|dir| crate::NotesRoot {
                path: fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf()),
                search: true,
            })
    })
}

/// A temporary directory that is the only entry of its temporary parent.
///
/// A browser reads the parent of its directory. The system temporary
/// directory can hold many thousands of entries, and a browser rooted
/// directly in it reads them all, which slows a test while the suite runs.
pub(crate) struct TestDir {
    /// The parent, which removes the directory with itself.
    _parent: TempDir,
    /// The directory.
    path: PathBuf,
}

impl TestDir {
    /// Return the directory's path.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

/// Create an empty temporary directory alone in a small parent.
pub(crate) fn test_dir() -> io::Result<TestDir> {
    let parent = tempdir()?;
    let path = parent.path().join("root");
    fs::create_dir(&path)?;
    Ok(TestDir {
        _parent: parent,
        path,
    })
}

/// Return the shared test tree used across this crate's tests.
pub(crate) fn test_tree() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata/tree")
}

#[test]
fn preview_config_fixture_typechecks() -> anyhow::Result<()> {
    let source = fs::read_to_string(test_tree().join("config.luau"))?;
    let checked = CanopyBuilder::new()
        .build()?
        .check_script("config.luau", &source)?;
    assert!(!checked.has_errors(), "{:?}", checked.diagnostics());
    Ok(())
}

/// Return the foreground and background colors rendered under `text`.
pub(crate) fn colors_of(harness: &Harness, text: &str) -> Option<(Color, Color)> {
    let lines = harness.tbuf().lines();
    let (y, column) = lines
        .iter()
        .enumerate()
        .find_map(|(y, line)| line.find(text).map(|column| (y, column)))?;
    let x = lines[y][..column].chars().count();
    harness
        .buf()
        .get(Point {
            x: u32::try_from(x).ok()?,
            y: u32::try_from(y).ok()?,
        })
        .map(|cell| (cell.style.fg, cell.style.bg))
}

/// Return the first screen column that shows `text`.
pub(crate) fn column_of(harness: &Harness, text: &str) -> Option<usize> {
    harness
        .tbuf()
        .lines()
        .iter()
        .find_map(|line| line.find(text).map(|column| line[..column].chars().count()))
}

/// Return the rendered width of each of the three columns, read from the
/// sides of their boxes, or a scrollbar thumb on one, on the first row
/// inside the frame.
pub(crate) fn column_widths(harness: &Harness) -> [u32; 3] {
    let line = &harness.tbuf().lines()[2];
    let sides: Vec<u32> = line
        .chars()
        .enumerate()
        .filter(|(_, character)| matches!(character, '\u{2502}' | '\u{2588}'))
        .map(|(index, _)| u32::try_from(index).expect("column fits u32"))
        .collect();
    assert_eq!(sides.len(), 4, "four box sides in {line:?}");
    [
        sides[1] - sides[0] - 1,
        sides[2] - sides[1] - 1,
        sides[3] - sides[2] - 1,
    ]
}

/// Return the last rendered line.
pub(crate) fn footer(harness: &Harness) -> String {
    harness.tbuf().lines().last().cloned().unwrap_or_default()
}

/// Build a browser of the given size on a directory of numbered files.
pub(crate) fn numbered_browser(
    count: usize,
    width: u32,
    height: u32,
) -> anyhow::Result<(TempDir, Harness)> {
    let root = tempdir()?;
    for entry in 1..=count {
        fs::write(root.path().join(format!("file-{entry:03}.txt")), "")?;
    }
    let mut harness = browser(root.path(), width, height)?;
    harness.render()?;
    Ok((root, harness))
}

/// Build a harness of the given size over a browser of `path`.
pub(crate) fn browser(path: impl AsRef<Path>, width: u32, height: u32) -> Result<Harness> {
    Harness::builder(FileSelect::new(path)?)
        .register::<FileSelect>()
        .size(width, height)
        .build()
}

/// Build a browser for checks that locate box characters or drag a text track.
pub(crate) fn glyph_browser(path: impl AsRef<Path>, width: u32, height: u32) -> Result<Harness> {
    Harness::builder(FileSelect::new(path)?)
        .register::<FileSelect>()
        .size(width, height)
        .frame_mode(FrameMode::Glyphs)
        .build()
}

/// Return the current listing's scroll offset.
pub(crate) fn listing_offset(harness: &Harness) -> u32 {
    let node = harness
        .find_nodes("**/current_listing")
        .expect("valid path")[0];
    harness
        .canopy
        .with_root_view(|view| view.view_of(node).expect("listing view").scroll.y)
}

/// Send one mouse event at a screen cell.
pub(crate) fn mouse_at(
    harness: &mut Harness,
    action: mouse::Action,
    x: i32,
    y: i32,
) -> anyhow::Result<()> {
    use canopy::input::key;
    let button = match action {
        mouse::Action::Down | mouse::Action::Drag | mouse::Action::Up => mouse::Button::Left,
        _ => mouse::Button::None,
    };
    harness.mouse(mouse::MouseEvent {
        offset: None,
        action,
        button,
        modifiers: key::Empty,
        location: canopy::geom::PointI32 { x, y },
    })?;
    Ok(())
}

/// Return a wake handle for a worker under test. Its owner is gone, so a wake
/// reports expiry and the worker's sends still succeed.
pub(crate) fn wake_handle() -> NodeWakeHandle {
    CanopyBuilder::new()
        .build()
        .and_then(|mut canopy| {
            canopy.with_root_context(|context| context.wake_handle(PollLifetime::Node))
        })
        .expect("a test wake handle")
}

/// Turn the harness until the view shows what it loads, such as an image's
/// pixels, then render.
pub(crate) fn wait_for_view(harness: &mut Harness) -> Result<()> {
    harness.wait_until(Duration::from_secs(5), |harness| {
        Ok(harness.with_root_widget(|browser: &mut FileSelect| browser.view_ready()))
    })?;
    harness.render()
}
