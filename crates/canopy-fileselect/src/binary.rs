//! What the view shows in place of a binary file's text: what libmagic's
//! rules say the file is, as the `file` command says it, then its media type,
//! size, and entropy, the strings it holds, and a hex dump of its first bytes.
//!
//! Everything comes from the bounded head that the view read, so a large
//! file costs no more to describe than a small one. The rules get the head
//! as a slice, because pure-magic's own file reader reads up to 7 MiB.

use std::sync::LazyLock;

use canopy_widgets::format;
use pure_magic::MagicDb;

use crate::entry::sanitize_line;

/// libmagic's rules, compiled into the program, which load on the first
/// binary view. Rules that fail to load leave every file undescribed.
static MAGIC: LazyLock<Option<MagicDb>> = LazyLock::new(|| magic_db::load().ok());

/// Bytes the hex dump shows.
const DUMP_BYTES: usize = 128;
/// Bytes on one line of the hex dump, so the dump fits a narrow view.
const DUMP_WIDTH: usize = 8;
/// Bytes of each block whose entropy decides whether its strings show.
const STRING_BLOCK: usize = 1024;
/// Entropy in bits per byte above which a block reads as compressed or
/// encrypted, so that the strings found in it are noise.
const NOISE_ENTROPY: f64 = 7.0;
/// Entropy in bits per byte from which the whole head reads as compressed
/// or encrypted.
const DENSE_ENTROPY: f64 = 7.5;
/// Fewest characters of a string that shows.
const STRING_MIN: usize = 6;
/// Letters in a row that make a run of printable bytes a string, so that a
/// run of punctuation and digits does not.
const STRING_LETTERS: usize = 4;
/// Most strings shown.
const STRING_LIMIT: usize = 32;
/// Most characters shown of one string.
const STRING_WIDTH: usize = 96;
/// Width of the labels of the summary.
const LABEL_WIDTH: usize = 9;

/// Return the lines that describe a binary file: `head` holds its first
/// bytes, `size` is its length, and `extension`, its name's, hints at its
/// format.
pub(crate) fn describe(head: &[u8], size: u64, extension: Option<&str>) -> Vec<String> {
    let found = MAGIC
        .as_ref()
        .and_then(|magic| magic.first_magic_slice(head, extension).ok());
    let media = found
        .as_ref()
        .map(|found| sanitize_line(found.mime_type()))
        .filter(|media| !media.is_empty());
    let mut lines = match found.filter(|found| !found.is_default()) {
        Some(found) => identity(&found.message()),
        None => vec!["unidentified binary data".to_owned()],
    };
    let partial = (head.len() as u64) < size;
    lines.push(String::new());
    if let Some(media) = media {
        lines.push(labelled("media", &media));
    }
    lines.push(labelled(
        "size",
        &format!("{} · {} bytes", format::bytes(size), format::grouped(size)),
    ));
    if !head.is_empty() {
        let bits = entropy(head);
        let mut clauses = vec![format!("{bits:.2} bits per byte")];
        if bits >= DENSE_ENTROPY {
            clauses.push("compressed or encrypted".to_owned());
        }
        if partial {
            clauses.push(format!("of the first {}", format::bytes(head.len() as u64)));
        }
        lines.push(labelled("entropy", &clauses.join(", ")));
    }
    let strings = strings(head);
    if !strings.is_empty() {
        lines.push(String::new());
        lines.push("strings".to_owned());
        lines.extend(strings.into_iter().map(|string| format!("  {string}")));
    }
    let shown = &head[..head.len().min(DUMP_BYTES)];
    lines.push(String::new());
    lines.push(if (shown.len() as u64) < size {
        format!("first {} bytes", shown.len())
    } else {
        "bytes".to_owned()
    });
    lines.extend(hex_dump(shown));
    lines
}

/// Return the lines of libmagic's `message`: the file's type, then each
/// detail, indented below it.
fn identity(message: &str) -> Vec<String> {
    let mut parts = split_message(message)
        .into_iter()
        .map(|part| sanitize_line(&part));
    let mut lines: Vec<String> = parts.next().into_iter().collect();
    lines.extend(parts.map(|part| format!("  {part}")));
    lines
}

/// Return a line of the summary: `label`, padded, then `value`.
fn labelled(label: &str, value: &str) -> String {
    format!("{label:<LABEL_WIDTH$}{value}")
}

/// Split libmagic's message into its type and details.
///
/// The message joins them with commas, as `JPEG image data, baseline,
/// 1536x2048` does. A comma inside quotes or brackets belongs to its detail,
/// and a bracketed group, such as one architecture of a universal binary,
/// is a detail of its own.
fn split_message(message: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut part = String::new();
    let mut depth = 0_usize;
    let mut quoted = false;
    let mut characters = message.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '"' => quoted = !quoted,
            '[' if !quoted && depth == 0 && part.ends_with(' ') && !part.trim().is_empty() => {
                parts.push(part.trim().to_owned());
                part.clear();
                depth += 1;
            }
            '[' | '(' | '<' | '{' if !quoted => depth += 1,
            ']' | ')' | '>' | '}' if !quoted => depth = depth.saturating_sub(1),
            ',' if !quoted && depth == 0 && characters.peek() == Some(&' ') => {
                characters.next();
                parts.push(part.trim().to_owned());
                part.clear();
                continue;
            }
            _ => {}
        }
        part.push(character);
    }
    parts.push(part.trim().to_owned());
    parts.retain(|part| !part.is_empty());
    parts
}

/// Return the Shannon entropy of `bytes`, in bits per byte.
fn entropy(bytes: &[u8]) -> f64 {
    let mut counts = [0_usize; 256];
    for byte in bytes {
        counts[usize::from(*byte)] += 1;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "entropy shows two decimals, and the view reads a bounded head"
    )]
    let total = bytes.len() as f64;
    counts
        .iter()
        .filter(|count| **count > 0)
        .map(|count| {
            #[expect(clippy::cast_precision_loss, reason = "a count of the bounded head")]
            let share = *count as f64 / total;
            -share * share.log2()
        })
        .sum()
}

/// Return the lines of a hex dump of `bytes`: the offset, the bytes in hex,
/// and the bytes as text, with a dot for each byte that is not printable.
fn hex_dump(bytes: &[u8]) -> Vec<String> {
    bytes
        .chunks(DUMP_WIDTH)
        .enumerate()
        .map(|(row, chunk)| {
            let hex = chunk
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<Vec<_>>()
                .join(" ");
            let text: String = chunk
                .iter()
                .map(|byte| {
                    if byte.is_ascii_graphic() || *byte == b' ' {
                        char::from(*byte)
                    } else {
                        '.'
                    }
                })
                .collect();
            format!(
                "{:08x}  {hex:<width$}  {text}",
                row * DUMP_WIDTH,
                width = DUMP_WIDTH * 3 - 1
            )
        })
        .collect()
}

/// Return the strings of `bytes`, each once, in the order they first appear.
///
/// A string is a run of printable ASCII that holds a few letters in a row.
/// Compressed and encrypted bytes hold such runs by chance, so the strings
/// come only from the blocks whose entropy is below that of such bytes.
fn strings(bytes: &[u8]) -> Vec<String> {
    let mut found = Vec::new();
    for block in bytes.chunks(STRING_BLOCK) {
        if entropy(block) > NOISE_ENTROPY {
            continue;
        }
        let runs = block.split(|byte| !(byte.is_ascii_graphic() || *byte == b' '));
        for run in runs {
            let worded = run
                .windows(STRING_LETTERS)
                .any(|letters| letters.iter().all(u8::is_ascii_alphabetic));
            let string = String::from_utf8_lossy(run).trim().to_owned();
            if !worded || string.len() < STRING_MIN {
                continue;
            }
            let string = clip(string);
            if found.contains(&string) {
                continue;
            }
            found.push(string);
            if found.len() == STRING_LIMIT {
                return found;
            }
        }
    }
    found
}

/// Return `string` cut to [`STRING_WIDTH`] characters, with an ellipsis
/// where it was cut.
fn clip(string: String) -> String {
    if string.chars().count() <= STRING_WIDTH {
        return string;
    }
    let mut clipped: String = string.chars().take(STRING_WIDTH - 1).collect();
    clipped.push('…');
    clipped
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first bytes of a baseline JPEG with a JFIF header.
    const JPEG: &[u8] = &[
        0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x01, 0x00,
        0x48, 0x00, 0x48, 0x00, 0x00, 0xff, 0xdb, 0x00, 0x43, 0x00,
    ];

    #[test]
    fn a_message_splits_into_its_type_and_details() {
        assert_eq!(
            split_message("JPEG image data, JFIF standard 1.01, baseline, 1536x2048"),
            [
                "JPEG image data",
                "JFIF standard 1.01",
                "baseline",
                "1536x2048"
            ]
        );
        assert_eq!(
            split_message(r#"gzip compressed data, was "a, b.bin", from Unix"#),
            ["gzip compressed data", r#"was "a, b.bin""#, "from Unix"],
            "a comma between quotes belongs to its detail"
        );
        assert_eq!(
            split_message(
                "Mach-O universal binary with 2 architectures: \
                 [x86_64: Mach-O 64-bit, flags:<PIE>] [arm64: Mach-O 64-bit, flags:<PIE>]"
            ),
            [
                "Mach-O universal binary with 2 architectures:",
                "[x86_64: Mach-O 64-bit, flags:<PIE>]",
                "[arm64: Mach-O 64-bit, flags:<PIE>]",
            ],
            "each bracketed group is a detail, whole"
        );
        assert_eq!(split_message("data"), ["data"]);
    }

    #[test]
    fn a_jpeg_head_reads_as_the_file_command_reads_it() {
        let lines = describe(JPEG, 336_794, Some("jpg"));
        assert_eq!(lines[0], "JPEG image data");
        assert_eq!(lines[1], "  JFIF standard 1.01");
        assert!(
            lines.contains(&"media    image/jpeg".to_owned()),
            "{lines:#?}"
        );
        assert!(
            lines.contains(&"size     329k · 336,794 bytes".to_owned()),
            "{lines:#?}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("entropy  ") && line.ends_with(", of the first 25")),
            "a partial head says how much it measured: {lines:#?}"
        );
        assert!(lines.contains(&"first 25 bytes".to_owned()), "{lines:#?}");
        assert!(
            lines.contains(&"00000000  ff d8 ff e0 00 10 4a 46  ......JF".to_owned()),
            "{lines:#?}"
        );
        assert!(
            lines.contains(&"00000018  00                       .".to_owned()),
            "a short last row keeps the text column aligned: {lines:#?}"
        );
    }

    #[test]
    fn bytes_that_no_rule_knows_are_unidentified() {
        let bytes = [0x01_u8, 0x00, 0x7f, 0x13];
        let lines = describe(&bytes, 4, None);
        assert_eq!(lines[0], "unidentified binary data");
        assert!(lines.contains(&"bytes".to_owned()), "a whole file says so");
        assert!(!lines.contains(&"strings".to_owned()));
    }

    #[test]
    fn strings_come_from_structured_blocks_only() {
        let mut bytes = b"\0\0header SQLite format 3\0\0CREATE TABLE t(x)\0".to_vec();
        bytes.extend_from_slice(b"\0\0header SQLite format 3\0");
        bytes.resize(STRING_BLOCK, 0);
        // A block that holds each byte value four times holds the most
        // entropy a block can, though its printable bytes run in order.
        bytes.extend((0..=255).cycle().take(STRING_BLOCK));
        assert_eq!(
            strings(&bytes),
            ["header SQLite format 3", "CREATE TABLE t(x)"],
            "each string shows once, and a dense block shows none"
        );
    }

    #[test]
    fn entropy_spans_one_value_to_every_value() {
        assert!(entropy(&[7; 64]).abs() < f64::EPSILON);
        let every: Vec<u8> = (0..=255).collect();
        assert!((entropy(&every) - 8.0).abs() < 1e-9);
    }

    #[test]
    fn a_long_string_is_clipped() {
        let clipped = clip("a".repeat(STRING_WIDTH + 10));
        assert_eq!(clipped.chars().count(), STRING_WIDTH);
        assert!(clipped.ends_with('…'));
        assert_eq!(clip("short".to_owned()), "short");
    }
}
