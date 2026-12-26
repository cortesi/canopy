//! Path display: the header path, home abbreviation, and IO error context.

use std::{io, ops::Range, path::Path, sync::LazyLock};

use canopy::{error::Error, text};
use canopy_widgets::format::Home;

/// The user's home directory, from `HOME`.
static HOME: LazyLock<Home> = LazyLock::new(Home::from_env);

/// How a run of the header shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeaderStyle {
    /// The path that leads to the last component.
    Path,
    /// A link that the browser crossed, and its marker.
    Link,
    /// The last component.
    Name,
}

/// The marker that follows a crossed link, as the listing marks a link.
const LINK_MARKER: &str = "@";

/// Format the header bar as runs of styled text: the path leading to the
/// last component, the component itself, and the links crossed on the way,
/// keeping the path's tail when columns are short.
///
/// `links` holds, for each crossed link, the number of components of `path`
/// up to and including it. Each crossed link carries the link marker. When
/// home abbreviation or trimming hides every crossed link, `~` or the trim
/// marker carries it instead, so the header always shows that the path
/// crossed a link.
pub(crate) fn header_spans(path: &Path, links: &[usize], width: u32) -> Vec<(String, HeaderStyle)> {
    let budget = (width as usize).saturating_sub(2);
    if budget == 0 {
        return Vec::new();
    }
    let (text, marks) = marked_path(path, links);
    // A path is identified by its tail, so one too wide for the bar loses its
    // head. The picker's rows trim the same way, through the same helper.
    let (mut marker, mut kept) = text::split_start(&text, budget);
    let shown = |kept: &str| marks.iter().any(|mark| mark.end > text.len() - kept.len());
    let mut marker_link = false;
    if !marks.is_empty() && !marker.is_empty() && !shown(kept) {
        (marker, kept) = text::split_start(&text, budget.saturating_sub(1));
        marker_link = true;
    }
    let offset = text.len() - kept.len();
    // The name follows the last separator the kept text holds. A root such
    // as "/" or "~" is all name, and a clipped path with no separator left
    // leads with the marker alone.
    let split = kept
        .rfind('/')
        .map(|index| index + 1)
        .filter(|&split| split < kept.len())
        .unwrap_or(0);

    let mut spans = vec![(" ".to_owned(), HeaderStyle::Path)];
    if marker_link {
        let trimmed = marker.trim_end();
        spans.push((trimmed.to_owned(), HeaderStyle::Path));
        spans.push((LINK_MARKER.to_owned(), HeaderStyle::Link));
        spans.push((marker[trimmed.len()..].to_owned(), HeaderStyle::Path));
    } else {
        spans.push((marker.to_owned(), HeaderStyle::Path));
    }
    // Each byte of the kept text takes the style of its part, and a crossed
    // link's own; in the name, only the link marker takes the link style.
    let style_at = |index: usize| {
        let link = marks.iter().any(|mark| mark.contains(&(offset + index)));
        let name = index >= split;
        match (name, link) {
            (true, true) if kept[index..].starts_with(LINK_MARKER) => HeaderStyle::Link,
            (true, _) => HeaderStyle::Name,
            (false, true) => HeaderStyle::Link,
            (false, false) => HeaderStyle::Path,
        }
    };
    for (index, character) in kept.char_indices() {
        let style = style_at(index);
        match spans.last_mut() {
            Some((run, last)) if *last == style => run.push(character),
            _ => spans.push((character.to_string(), style)),
        }
    }
    spans.push((" ".to_owned(), HeaderStyle::Name));
    spans.retain(|(run, _)| !run.is_empty());
    spans
}

/// Render `path` as the header shows it, with home abbreviated and a marker
/// after each crossed link, and return the byte ranges of the crossed links
/// with their markers.
fn marked_path(path: &Path, links: &[usize]) -> (String, Vec<Range<usize>>) {
    let total = path.components().count();
    let display = display_path(path);
    // Home abbreviation stands for the leading components it replaced.
    let home = if display == "~" {
        total
    } else if let Some(rest) = display.strip_prefix("~/") {
        total.saturating_sub(Path::new(rest).components().count())
    } else {
        0
    };
    let mut text = String::new();
    let mut marks = Vec::new();
    if home > 0 {
        text.push('~');
        if links.iter().any(|&link| link <= home) {
            let start = text.len();
            text.push_str(LINK_MARKER);
            marks.push(start..text.len());
        }
    }
    for (index, component) in path.components().enumerate().skip(home) {
        let part = component.as_os_str().to_string_lossy();
        if !text.is_empty() && !text.ends_with('/') {
            text.push('/');
        }
        let start = text.len();
        text.push_str(&part);
        if links.contains(&(index + 1)) {
            text.push_str(LINK_MARKER);
            marks.push(start..text.len());
        }
    }
    (text, marks)
}

/// Format the header bar as the path leading to the last component and the
/// component itself, keeping the path's tail when columns are short.
#[cfg(test)]
fn header_text(path: &Path, width: u32) -> (String, String) {
    let spans = header_spans(path, &[], width);
    let mut lead = String::new();
    let mut name = String::new();
    for (run, style) in spans {
        match style {
            HeaderStyle::Name => name.push_str(&run),
            HeaderStyle::Path | HeaderStyle::Link => lead.push_str(&run),
        }
    }
    (lead, name)
}

/// Render a path for display, abbreviating the user's home directory.
///
/// A host that shows a path beside this widget's own, such as in a dialog about
/// the selection, spells it the same way by going through here.
#[must_use]
pub fn display_path(path: &Path) -> String {
    HOME.path(path)
}

/// Return a human-readable basename, preserving filesystem roots.
pub(crate) fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Attach path context to an IO error, as an application error.
pub(crate) fn io_error(path: &Path, error: &io::Error) -> Error {
    Error::app(io::Error::new(
        error.kind(),
        format!("{}: {error}", path.display()),
    ))
}

#[cfg(test)]
mod tests {
    use std::{env, path::PathBuf};

    use super::*;

    #[test]
    fn header_keeps_the_path_tail() {
        // A bar marks where the leading path ends and the name begins.
        let header = |path: &str, width| {
            let (lead, name) = header_text(Path::new(path), width);
            format!("{lead}|{name}")
        };
        assert_eq!(header("/etc/nginx", 20), " /etc/|nginx ");
        assert_eq!(header("/etc", 10), " /|etc ");
        assert_eq!(header("/", 10), " |/ ");
        // A clipped path keeps a blank cell after its marker.
        assert_eq!(header("/usr/etc/nginx", 10), " … /|nginx ");
        assert_eq!(header("/etc/nginx", 8), " … |ginx ");
        assert_eq!(header("/etc", 1), "|");
    }

    /// Render the header of `path` with the crossed `links`, with links in
    /// brackets and the name after a bar.
    fn marked(path: &str, links: &[usize], width: u32) -> String {
        header_spans(Path::new(path), links, width)
            .into_iter()
            .map(|(run, style)| match style {
                HeaderStyle::Path => run,
                HeaderStyle::Link => format!("[{run}]"),
                HeaderStyle::Name => format!("|{run}"),
            })
            .collect()
    }

    #[test]
    fn a_crossed_link_carries_the_marker() {
        // `/repo/plans/sub`, with `plans` crossed: its third component.
        assert_eq!(
            marked("/repo/plans/sub", &[3], 40),
            " /repo/[plans@]/|sub| "
        );
        // The current directory itself is the link: only the marker takes
        // the link style.
        assert_eq!(marked("/repo/plans", &[3], 40), " /repo/|plans[@]| ");
    }

    #[test]
    fn trimming_keeps_the_marker() {
        // The trim drops the link, so the trim marker carries it, at the
        // cost of one column of the path.
        assert_eq!(marked("/repo/plans/deep/sub", &[3], 12), " …[@] eep/|sub| ");
        // A link that stays in view needs no help.
        assert_eq!(marked("/repo/plans/sub", &[3], 14), " … [plans@]/|sub| ");
    }

    #[test]
    fn home_abbreviation_keeps_the_marker() {
        let Some(home) = env::var_os("HOME").map(PathBuf::from) else {
            return;
        };
        if home.parent().is_none() {
            return;
        }
        let path = home.join("project");
        let crossed = home.components().count();
        let header = marked(&path.to_string_lossy(), &[crossed], 40);
        assert_eq!(header, " ~[@]/|project| ", "~ stands for the crossed link");
    }
}
