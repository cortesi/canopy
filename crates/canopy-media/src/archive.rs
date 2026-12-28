//! Bounded ZIP archive reading helpers shared by EPUB and DOCX extractors.
//!
//! Enforces strict ceilings on compressed archive size, per-entry decompressed
//! size, and total decompressed bytes across an archive so malformed or
//! zip-bomb documents never exhaust memory.

use std::{
    fs::{self, File},
    io::Read,
    path::Path,
};

use zip::ZipArchive;

use crate::PreviewError;

/// Largest compressed ZIP-based document (EPUB/DOCX) opened for preview (64
/// MiB).
pub const DOCUMENT_ARCHIVE_LIMIT: u64 = 64 * 1024 * 1024;

/// Maximum decompressed bytes read from any single XML/XHTML entry (4 MiB).
pub(crate) const ENTRY_READ_LIMIT: u64 = 4 * 1024 * 1024;

/// Maximum total decompressed bytes read across all entries of one document (16
/// MiB).
pub(crate) const TOTAL_READ_LIMIT: usize = 16 * 1024 * 1024;

/// Maximum generated Markdown output bytes for one document preview (512 KiB).
pub(crate) const MARKDOWN_OUTPUT_LIMIT: usize = 512 * 1024;

/// Most Markdown that a walk keeps of one part of a document: what the preview
/// shows, and all the blanks that an entry can hold, since the preview drops
/// blanks later. Text past it can never show.
#[expect(clippy::cast_possible_truncation, reason = "the entry limit is 4 MiB")]
pub(crate) const WALK_OUTPUT_LIMIT: usize = MARKDOWN_OUTPUT_LIMIT + ENTRY_READ_LIMIT as usize;

/// Most links, quotes, lists, table cells, or marks such as `strong` that a
/// preview shows inside one another. Each element counts alone, so `b` does not
/// use up the levels of `i`. Each level copies the text in it once more, so
/// deeper ones give their text alone.
pub(crate) const NESTED_MARK_LIMIT: usize = 512;

/// Notice appended when a document exceeds [`MARKDOWN_OUTPUT_LIMIT`] or
/// [`TOTAL_READ_LIMIT`].
pub(crate) const TRUNCATION_NOTICE: &str = "\n\n---\n\n*Preview truncated — document continues…*\n";

/// Open a regular ZIP archive at `path` within [`DOCUMENT_ARCHIVE_LIMIT`].
pub(crate) fn open_zip(path: &Path) -> Result<ZipArchive<File>, PreviewError> {
    let metadata = fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(PreviewError::NotRegularFile);
    }
    if metadata.len() > DOCUMENT_ARCHIVE_LIMIT {
        return Err(PreviewError::TooLarge {
            limit_bytes: DOCUMENT_ARCHIVE_LIMIT,
        });
    }
    let file = File::open(path)?;
    ZipArchive::new(file).map_err(|error| PreviewError::Decode(format!("invalid archive: {error}")))
}

/// Read `name` from `archive` as UTF-8 text (lossy on rare invalid bytes),
/// enforcing [`ENTRY_READ_LIMIT`] and subtracting from `budget`.
///
/// Returns `Ok(None)` if `name` is not present in the archive.
pub(crate) fn read_entry_text(
    archive: &mut ZipArchive<File>,
    name: &str,
    budget: &mut usize,
) -> Result<Option<String>, PreviewError> {
    if *budget == 0 {
        return Ok(None);
    }
    let normalized = normalize_zip_path(name);
    let mut entry = match archive.by_name(&normalized) {
        Ok(entry) => entry,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(error) => {
            return Err(PreviewError::Decode(format!(
                "archive entry {normalized}: {error}"
            )));
        }
    };
    let limit = ENTRY_READ_LIMIT.min(*budget as u64);
    let mut bytes = Vec::new();
    entry.by_ref().take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        bytes.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    }
    *budget = budget.saturating_sub(bytes.len());
    // Strip UTF-8 BOM if present.
    let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    Ok(Some(String::from_utf8_lossy(slice).into_owned()))
}

/// Normalize a relative ZIP member path: decode `%XX` escapes, convert `\` to
/// `/`, collapse `.` and `..`, and strip any leading `/`.
pub(crate) fn normalize_zip_path(raw: &str) -> String {
    let decoded = percent_decode(raw);
    let mut parts: Vec<&str> = Vec::new();
    for segment in decoded.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

/// Resolve `href` relative to `base_dir` inside a ZIP archive, dropping any
/// `#fragment` or `?query`.
pub(crate) fn resolve_relative(base_dir: &str, href: &str) -> String {
    let href = href
        .split('#')
        .next()
        .unwrap_or(href)
        .split('?')
        .next()
        .unwrap_or(href);
    if base_dir.is_empty() || href.starts_with('/') {
        normalize_zip_path(href)
    } else {
        normalize_zip_path(&format!("{base_dir}/{href}"))
    }
}

/// Decode `%XX` percent-escapes in a ZIP href.
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Append `chunk` to `out` without exceeding [`MARKDOWN_OUTPUT_LIMIT`].
/// Returns `false` if the output limit was reached and truncated.
pub(crate) fn push_bounded(out: &mut String, chunk: &str) -> bool {
    push_within(out, chunk, MARKDOWN_OUTPUT_LIMIT)
}

/// Append `chunk` to `out` without exceeding `limit` bytes. Returns `false` if
/// the limit was reached and truncated.
pub(crate) fn push_within(out: &mut String, chunk: &str, limit: usize) -> bool {
    if out.len() + chunk.len() <= limit {
        out.push_str(chunk);
        return true;
    }
    let remaining = limit.saturating_sub(out.len());
    if remaining > 0 {
        let mut end = remaining.min(chunk.len());
        while end > 0 && !chunk.is_char_boundary(end) {
            end -= 1;
        }
        out.push_str(&chunk[..end]);
    }
    false
}

/// Collapse runs of ASCII whitespace into single spaces for inline Markdown
/// text.
pub(crate) fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_whitespace() {
            pending_space = true;
        } else {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(ch);
        }
    }
    out
}

/// Escape pipe characters inside Markdown table cells.
pub(crate) fn escape_table_cell(text: &str) -> String {
    collapse_whitespace(text).replace('|', "\\|")
}

/// Render rows of cells that [`escape_table_cell`] made as a GFM Markdown
/// table, up to the first row that passes [`MARKDOWN_OUTPUT_LIMIT`]: a row is
/// as wide as the widest one, so short rows can grow far past the text that
/// they hold.
pub(crate) fn format_markdown_table(rows: &[Vec<String>]) -> String {
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if rows.is_empty() || cols == 0 {
        return String::new();
    }
    let mut out = String::new();
    let write_row = |out: &mut String, row: &[String]| {
        out.push('|');
        for i in 0..cols {
            out.push(' ');
            if let Some(cell) = row.get(i) {
                out.push_str(cell);
            }
            out.push_str(" |");
        }
        out.push('\n');
    };
    write_row(&mut out, &rows[0]);
    out.push('|');
    for _ in 0..cols {
        out.push_str(" --- |");
    }
    out.push('\n');
    for row in &rows[1..] {
        if out.len() > MARKDOWN_OUTPUT_LIMIT {
            break;
        }
        write_row(&mut out, row);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_of_short_rows_under_a_wide_one_stops_at_the_output_limit() {
        let cols = 2_000;
        let mut rows = vec![vec!["head".to_owned(); cols]];
        rows.extend(vec![vec!["cell".to_owned()]; 2_000]);
        let table = format_markdown_table(&rows);
        assert!(table.len() > MARKDOWN_OUTPUT_LIMIT, "{}", table.len());
        let row = cols * "| head ".len() + "|\n".len();
        assert!(
            table.len() <= MARKDOWN_OUTPUT_LIMIT + row,
            "{}",
            table.len()
        );
    }
}
