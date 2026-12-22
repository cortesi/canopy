//! The documentation quotes its code from the examples, which compile and run.
//!
//! Each `rust` block of a page in `docs/` is a run of lines of one `.rs` file
//! under `examples/`, at one indentation. Each `luau` block of
//! `getting-started.md` is a run of lines of one `.luau` file under
//! `examples/hello`. A commit that changes quoted code quotes it again. The
//! Luau of the other pages is fragments, which nothing checks.

use std::{fs, path::Path};

/// A fenced block of a Markdown page.
#[derive(Debug, PartialEq)]
struct Block<'a> {
    /// The line of the opening fence, from 1.
    line: usize,
    /// The first word of the info string, such as `rust`.
    language: &'a str,
    /// The lines between the fences, without the indentation that they share.
    text: Vec<&'a str>,
}

/// Return the fenced blocks of a Markdown page, in order.
fn blocks(page: &str) -> Vec<Block<'_>> {
    let mut blocks = Vec::new();
    let mut lines = page.lines().enumerate();
    while let Some((index, line)) = lines.next() {
        let Some(info) = line.trim_start().strip_prefix("```") else {
            continue;
        };
        let text = lines
            .by_ref()
            .map(|(_, line)| line)
            .take_while(|line| line.trim() != "```")
            .collect::<Vec<_>>();
        blocks.push(Block {
            line: index + 1,
            language: info.split([',', ' ']).next().unwrap_or(""),
            text: dedent(&text),
        });
    }
    blocks
}

/// Remove the indentation that every non-blank line of `text` shares.
fn dedent<'a>(text: &[&'a str]) -> Vec<&'a str> {
    let indent = text
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start().len())
        .min()
        .unwrap_or(0);
    text.iter()
        .map(|line| line.get(indent..).unwrap_or(""))
        .collect()
}

/// Return whether `text` is a run of lines of `source`, at one indentation.
/// An empty text quotes nothing.
fn quotes(source: &str, text: &[&str]) -> bool {
    let Some(first) = text.first() else {
        return false;
    };
    let source = source.lines().collect::<Vec<_>>();
    source.windows(text.len()).any(|window| {
        let Some(indent) = window[0].strip_suffix(first) else {
            return false;
        };
        indent.trim().is_empty()
            && window.iter().zip(text).all(|(line, expected)| {
                if expected.is_empty() {
                    line.trim().is_empty()
                } else {
                    line.strip_prefix(indent) == Some(expected)
                }
            })
    })
}

/// Return the text of each file with `extension` in `directory`, and in the
/// directories below it.
fn sources(directory: &Path, extension: &str) -> Vec<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(sources(&path, extension));
        } else if path.extension().is_some_and(|name| name == extension) {
            found.push(fs::read_to_string(path).unwrap());
        }
    }
    found
}

/// Return a report of each block of `page` in `language` that is a run of
/// lines in none of `sources`, with the name and the line of the page.
fn strays(name: &str, page: &str, language: &str, sources: &[String]) -> Vec<String> {
    blocks(page)
        .into_iter()
        .filter(|block| block.language == language)
        .filter(|block| !sources.iter().any(|source| quotes(source, &block.text)))
        .map(|block| {
            format!(
                "docs/{name}:{}: no example holds this {language} block; quote the example again:\n{}",
                block.line,
                block.text.join("\n")
            )
        })
        .collect()
}

#[test]
fn each_code_block_of_the_docs_quotes_an_example() {
    let root = crate::workspace_root();
    let rust = sources(&root.join("examples"), "rs");
    let hello = sources(&root.join("examples/hello"), "luau");
    let mut pages = fs::read_dir(root.join("docs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|name| name == "md"))
        .collect::<Vec<_>>();
    pages.sort();
    let mut reports = Vec::new();
    for path in pages {
        let name = path.file_name().unwrap().to_str().unwrap();
        // The suite of the guide sits at the root of an application workspace,
        // and the suite of hello beside its manifest.
        let page = fs::read_to_string(&path)
            .unwrap()
            .replace(r#"join("../../smoke")"#, r#"join("smoke")"#);
        reports.extend(strays(name, &page, "rust", &rust));
    }
    let guide = fs::read_to_string(root.join("docs/getting-started.md")).unwrap();
    for language in ["rust", "luau"] {
        assert!(
            blocks(&guide)
                .iter()
                .any(|block| block.language == language),
            "the guide has {language} blocks"
        );
    }
    reports.extend(strays("getting-started.md", &guide, "luau", &hello));
    assert!(reports.is_empty(), "{}", reports.join("\n\n"));
}

#[test]
fn a_block_quotes_a_run_of_lines_at_one_indentation() {
    let source = "fn a() {\n    if b {\n        c();\n\n        d();\n    }\n}\n";
    assert!(quotes(source, &["if b {", "    c();", "", "    d();", "}"]));
    assert!(quotes(source, &["c();"]));
    assert!(!quotes(source, &["c();", "d();"]), "a line is missing");
    assert!(!quotes(source, &["if b {", "c();"]), "two indentations");
    assert!(!quotes(source, &["b {"]), "part of a line");
    assert!(!quotes(source, &[]));
}

#[test]
fn a_stray_block_reports_its_page_and_line() {
    let page = "# Page\n\n```sh\ncargo run\n```\n\n- An item:\n\n  ```rust\n  let a = 1;\n  ```\n\n```rust\nlet b = 2;\n```\n";
    let parsed = blocks(page);
    assert_eq!(
        parsed[1],
        Block {
            line: 9,
            language: "rust",
            text: vec!["let a = 1;"],
        }
    );
    assert_eq!(parsed.len(), 3);
    let sources = ["    let a = 1;\n".to_owned()];
    assert_eq!(
        strays("page.md", page, "rust", &sources),
        ["docs/page.md:13: no example holds this rust block; quote the example again:\nlet b = 2;"]
    );
}
