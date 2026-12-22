//! The notice of a copy that has no subject to name.

use canopy::runtime::NoticePost;

/// Return the notice that says how many lines of `text` were copied, such as
/// `copied 1 line` or `copied 3 lines`.
///
/// [`Context::copy`](canopy::Context) posts no notice of its own, so a widget
/// posts this one after a copy. A caller that can name what it copied, such as
/// a path, writes its own.
pub fn copied_notice(text: &str) -> NoticePost {
    let lines = text.lines().count();
    let noun = if lines == 1 { "line" } else { "lines" };
    NoticePost::info(format!("copied {lines} {noun}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_names_its_lines() {
        for (text, message) in [
            ("one", "copied 1 line"),
            ("one\n", "copied 1 line"),
            ("one\ntwo\r\nthree", "copied 3 lines"),
            ("", "copied 0 lines"),
        ] {
            assert_eq!(copied_notice(text).message(), message, "{text:?}");
        }
    }
}
