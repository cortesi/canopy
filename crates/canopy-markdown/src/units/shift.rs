//! Where a byte of a text falls in an edit of the text.

/// Return where `byte` of `old` falls in `new`, an edit of it, on a character
/// boundary.
///
/// A byte before the first change, or after the last, keeps its place in the
/// text around it. Between them, the byte keeps its place in its line, found
/// again nearest to where the change in length moves it, and a byte in a blank
/// line keeps its distance to the next line with text. When that line is gone,
/// the byte takes the place that the change in length gives.
pub fn shift_byte(old: &str, new: &str, byte: usize) -> usize {
    let byte = old.floor_char_boundary(byte);
    let prefix = common(old.bytes(), new.bytes());
    if byte <= prefix {
        return new.floor_char_boundary(byte);
    }
    let shortest = old.len().min(new.len());
    let suffix = common(old.bytes().rev(), new.bytes().rev()).min(shortest - prefix);
    let tail = old.len() - byte;
    if tail <= suffix {
        return new.len() - tail;
    }
    // The change in length, applied to the byte, and kept between the
    // unchanged ends.
    let expected = (byte + new.len())
        .saturating_sub(old.len())
        .clamp(prefix, new.len() - suffix);
    // The line of the byte, or for a blank one, the next line with text.
    let line_start = |byte: usize| old[..byte].rfind('\n').map_or(0, |index| index + 1);
    let from = line_start(byte);
    let text = old[from..]
        .find(|character: char| !character.is_whitespace())
        .map(|index| from + index);
    let found = text.and_then(|text| {
        let start = line_start(text);
        let end = old[text..]
            .find('\n')
            .map_or(old.len(), |index| text + index);
        let line = &old[start..end];
        let whole = |index: usize| {
            (index == 0 || new.as_bytes()[index - 1] == b'\n')
                && matches!(new.as_bytes().get(index + line.len()), None | Some(b'\n'))
        };
        new.match_indices(line)
            .map(|(index, _)| index)
            .filter(|&index| whole(index))
            .min_by_key(|&index| index.abs_diff((expected + start).saturating_sub(byte)))
            .map(|index| (index + byte).saturating_sub(start))
    });
    new.floor_char_boundary(found.unwrap_or(expected))
}

/// Return how many bytes `a` and `b` share before they differ.
fn common(a: impl Iterator<Item = u8>, b: impl Iterator<Item = u8>) -> usize {
    a.zip(b).take_while(|(a, b)| a == b).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shifted_byte_follows_its_text_around_an_edit() {
        let text = "one two three";
        for (old, new, byte, expected) in [
            // Before, after, and inside one change.
            (text, "one 2 two three", 2, 2),
            (text, "one 2 two three", 8, 10),
            (text, "one 2 three", 5, 4),
            (text, "one 2 three", 8, 6),
            (text, "one two three!", 13, 13),
            // A change inside a character, and of an empty text.
            ("aé", "aè", 2, 1),
            ("", "new text", 0, 0),
            // A byte past the end, and a text that goes.
            (text, text, 99, 13),
            (text, "", 8, 0),
        ] {
            assert_eq!(shift_byte(old, new, byte), expected, "{old:?} {new:?}");
        }
    }

    #[test]
    fn a_byte_between_two_changes_follows_its_line() {
        let old = "a\nkeep\nx\nb\nkeep\nc\n";
        let new = "a\nnew\nkeep\nx\nb\nkeep\nc!\n";
        // Each `keep` finds the nearest of the two.
        assert_eq!(shift_byte(old, new, 13), 17);
        assert_eq!(shift_byte(old, new, 3), 7);
        // The end of a blank line goes with the line after it.
        let old = "a\n\nkeep\nb\n";
        let new = "a, long\n\nkeep\nb\nand more\n";
        assert_eq!(shift_byte(old, new, 2), 8);
        // A line that is gone takes the place that the length gives.
        assert_eq!(shift_byte("top\ngone\nend", "head\nend!", 5), 2);
    }
}
