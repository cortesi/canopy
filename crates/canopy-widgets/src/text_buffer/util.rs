use canopy::text;

/// Replace each line break with a space for single-line text. A CRLF is one
/// line break.
pub fn single_line(text: &str) -> String {
    text.replace("\r\n", "\n").replace(['\n', '\r'], " ")
}

/// Return the grapheme boundary immediately before a char column, or 0.
pub fn prev_grapheme_boundary(line: &str, column: usize) -> usize {
    let mut previous = 0usize;
    let mut count = 0usize;
    for grapheme in text::graphemes(line) {
        if count >= column {
            break;
        }
        previous = count;
        count = count.saturating_add(grapheme.chars().count());
    }
    if count < column { count } else { previous }
}

/// Return the grapheme boundary immediately after a char column, or the column
/// itself.
pub fn next_grapheme_boundary(line: &str, column: usize) -> usize {
    let mut count = 0usize;
    for grapheme in text::graphemes(line) {
        let next = count.saturating_add(grapheme.chars().count());
        if column < next {
            return next;
        }
        count = next;
    }
    column
}
