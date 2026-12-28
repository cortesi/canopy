//! Input made to exhaust the stack or the clock.
//!
//! Each text is long enough that work that grows with its square passes the
//! time limit of a test many times over, and work in proportion to it takes
//! a second or two.
#![allow(missing_docs, clippy::tests_outside_test_module)]

use canopy_xmark::{Options, Parser, hide_comments, section};

/// Read every event of `text`, as a reader of an Obsidian note does.
fn read(text: &str) -> usize {
    let hidden = hide_comments(text, Options::obsidian());
    Parser::new_ext(&hidden, Options::obsidian())
        .into_offset_iter()
        .count()
}

/// Text with `levels` of emphasis, each inside the one before.
fn nested_emphasis(levels: usize) -> String {
    format!("{}x{}", "*a _b ".repeat(levels), " c_ d*".repeat(levels))
}

#[test]
fn deep_emphasis_needs_no_deep_stack() {
    let text = nested_emphasis(50_000);
    assert!(read(&text) > 100_000);
}

#[test]
fn a_heading_id_of_deep_emphasis_needs_no_deep_stack() {
    let text = format!("# {}\n", nested_emphasis(50_000));
    assert!(Parser::new_ext(&text, Options::ENABLE_HEADING_IDS).count() > 100_000);
}

#[test]
fn a_long_run_of_hidden_paragraphs_needs_no_deep_stack() {
    assert_eq!(read(&"%%a%% %%b%%\n\n".repeat(100_000)), 0);
}

#[test]
fn comments_among_code_spans_take_linear_time() {
    read(&"`a` %% ".repeat(40_000));
}

#[test]
fn comments_on_one_line_take_linear_time() {
    read(&"a %%b%% ".repeat(40_000));
}

#[test]
fn unclosed_inline_footnotes_take_linear_time() {
    read(&"^[a ".repeat(80_000));
}

#[test]
fn nested_inline_footnotes_take_linear_time() {
    read(&format!("{}{}", "^[a ".repeat(80_000), "]".repeat(80_000)));
}

#[test]
fn inline_footnotes_of_many_blocks_take_linear_time() {
    read(&"a^[b]\n\n".repeat(160_000));
}

#[test]
fn words_that_begin_no_address_take_linear_time() {
    read(&"a_".repeat(100_000));
}

#[test]
fn hosts_without_a_domain_take_linear_time() {
    read(&"www._".repeat(80_000));
}

#[test]
fn closing_parentheses_after_a_link_take_linear_time() {
    read(&format!("www.a.b/{}", ")".repeat(200_000)));
}

#[test]
fn rules_that_open_no_front_matter_take_linear_time() {
    read(&"---\t\na\n\n".repeat(40_000));
}

#[test]
fn a_block_among_many_takes_linear_time() {
    let text: String = (0..100_000).map(|id| format!("a ^{id}\n\n")).collect();
    assert!(section(&text, "^99999").is_some());
}

#[test]
fn lines_that_continue_a_deep_quote_take_linear_time() {
    read(&format!(
        "{}a\n{}",
        "> ".repeat(100_000),
        "b\n".repeat(100_000)
    ));
}

#[test]
fn a_link_title_of_many_lines_takes_linear_time() {
    read(&format!("[a](u \"{}\")", "b\n".repeat(120_000)));
}

#[test]
fn nested_embeds_take_linear_time() {
    read(&format!(
        "{}a{}",
        "![[".repeat(120_000),
        "]]".repeat(120_000)
    ));
}
