//! Checks of the bundled Blood grammar.
//!
//! Upstream records no scopes for its grammar, so these tests state the
//! scopes of the constructs that a conversion from TextMate can break: rules
//! that nest, that end on a back-reference, or that end without a match. One
//! more test parses every Blood file below the directory that
//! `BLOOD_CHECKOUT` names, and `cargo xtask blood-grammar` runs it after each
//! conversion.

#[cfg(test)]
mod tests {
    use std::{
        env, fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicUsize, Ordering},
        thread,
    };

    use syntect::parsing::{ParseState, ScopeStack, SyntaxDefinition, SyntaxSet, SyntaxSetBuilder};

    /// Return a set holding only the bundled Blood grammar.
    fn grammar() -> SyntaxSet {
        let text = include_str!("../syntaxes/Blood.sublime-syntax");
        let definition =
            SyntaxDefinition::load_from_str(text, true, None).expect("the grammar loads");
        let mut builder = SyntaxSetBuilder::new();
        builder.add(definition);
        builder.build()
    }

    /// Parse `source`. Return each run of text that shares a scope stack with
    /// its scopes, and the scopes left open at the end.
    fn parse(set: &SyntaxSet, source: &str) -> (Vec<(String, String)>, String) {
        let mut state = ParseState::new(&set.syntaxes()[0]);
        let mut stack = ScopeStack::new();
        let mut runs = Vec::new();
        for line in source.split_inclusive('\n') {
            let mut start = 0;
            for (index, op) in state.parse_line(line, set).expect("the line parses") {
                if index > start {
                    runs.push((line[start..index].to_string(), scopes(&stack)));
                    start = index;
                }
                stack.apply(&op).expect("the scope op applies");
            }
            runs.push((line[start..].to_string(), scopes(&stack)));
        }
        (runs, scopes(&stack))
    }

    /// Return the scopes of `stack`, outermost first.
    fn scopes(stack: &ScopeStack) -> String {
        stack
            .as_slice()
            .iter()
            .map(|scope| scope.build_string())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Check the innermost scope of the first run of `source` that is exactly
    /// each text, in order, and that the source leaves no scope open.
    #[track_caller]
    fn check(source: &str, expected: &[(&str, &str)]) {
        let (runs, open) = parse(&grammar(), source);
        let mut rest = runs.iter();
        for (text, scope) in expected {
            let (_, scopes) = rest
                .find(|(run, _)| run.trim() == *text)
                .unwrap_or_else(|| panic!("no run `{text}` in order in {runs:#?}"));
            let innermost = scopes.rsplit(' ').next().unwrap_or_default();
            assert_eq!(innermost, format!("{scope}.blood"), "`{text}` in {runs:#?}");
        }
        assert_eq!(open, "source.blood", "a scope stays open: {runs:#?}");
    }

    #[test]
    fn definitions_scope_their_parts() {
        check(
            "/// Doc.\npub fn price(item: str) -> Option<f64> { 1_000u64 } // note\n",
            &[
                ("/// Doc.", "comment.line.documentation"),
                ("pub", "storage.modifier"),
                ("fn", "storage.type"),
                ("price", "entity.name.function"),
                ("str", "support.type.primitive"),
                ("->", "keyword.operator"),
                ("Option", "entity.name.type"),
                ("f64", "support.type.primitive"),
                ("1_000u64", "constant.numeric"),
                ("// note", "comment.line.double-slash"),
            ],
        );
    }

    #[test]
    fn interpolation_nests() {
        check(
            "let s = \"a $name ${f(\"b ${n + 1}\", { 2 })} $$c \\n\"\nlet t = 3\n",
            &[
                ("\"a", "string.quoted.double"),
                ("$name", "variable.interpolation"),
                ("${", "punctuation.section.embedded.begin"),
                ("f", "entity.name.function"),
                ("\"b", "string.quoted.double"),
                ("${", "punctuation.section.embedded.begin"),
                ("1", "constant.numeric"),
                ("}", "punctuation.section.embedded.end"),
                ("2", "constant.numeric"),
                ("}", "punctuation.section.embedded.end"),
                ("$$", "constant.character.escape"),
                ("\\n", "constant.character.escape"),
                ("let", "keyword.other"),
            ],
        );
    }

    #[test]
    fn a_raw_string_ends_at_its_own_hashes() {
        check(
            "let s = r##\"a \"# ${b} \\n\"##\nlet t = 3\n",
            &[
                ("r", "storage.type.string"),
                ("##\"a \"# ${b} \\n\"##", "string.quoted.double.raw"),
                ("let", "keyword.other"),
            ],
        );
    }

    #[test]
    fn a_block_string_ends_at_a_line_of_its_own() {
        check(
            "let s = \"\"\"\n    say \"hi\" $name\n    \"\"\"\nlet t = 3\n",
            &[
                ("say \"hi\"", "string.quoted.triple"),
                ("$name", "variable.interpolation"),
                ("\"\"\"", "string.quoted.triple"),
                ("let", "keyword.other"),
            ],
        );
    }

    #[test]
    fn a_raw_identifier_is_no_keyword() {
        check(
            "let r#fn = 1\n",
            &[("r#fn", "variable.other"), ("1", "constant.numeric")],
        );
    }

    #[test]
    fn an_attribute_ends_before_its_definition() {
        check(
            "@derive(Copy, Eq)\npub struct Line { sku: str }\n@inline fn f() {}\n",
            &[
                ("@", "punctuation.definition.annotation"),
                ("derive", "entity.name.attribute"),
                ("Copy", "entity.name.type"),
                ("pub", "storage.modifier"),
                ("inline", "entity.name.attribute"),
                ("fn", "storage.type"),
            ],
        );
    }

    #[test]
    fn a_condition_head_ends_at_its_body() {
        check(
            "if race is .Some(v) { race { } } else { match all { .None => 0 } }\n",
            &[
                ("if", "keyword.control"),
                ("race", "source"),
                ("is", "keyword.other"),
                (".Some", "variable.other.enummember"),
                ("race", "keyword.control"),
                ("else", "keyword.control"),
                ("match", "keyword.control"),
                (".None", "variable.other.enummember"),
                ("0", "constant.numeric"),
            ],
        );
    }

    #[test]
    #[ignore = "reads an upstream checkout; cargo xtask blood-grammar runs it"]
    fn every_upstream_source_closes_its_scopes() {
        let checkout = env::var("BLOOD_CHECKOUT").expect("BLOOD_CHECKOUT names a directory");
        let mut files = Vec::new();
        collect(Path::new(&checkout), &mut files);
        files.sort();
        assert!(!files.is_empty(), "{checkout} has no Blood files");
        let set = grammar();
        // Upstream holds thousands of files, so half the cores share them. Each
        // takes the next file when it is free, since sizes differ widely.
        let next = AtomicUsize::new(0);
        let work = || {
            let mut open = Vec::new();
            while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                let source = fs::read_to_string(path).expect("a source reads");
                let (_, scopes) = parse(&set, &source);
                if scopes != "source.blood" {
                    open.push(format!("{}: {scopes}", path.display()));
                }
            }
            open
        };
        let workers = thread::available_parallelism().map_or(1, |cores| cores.get().div_ceil(2));
        let mut open = thread::scope(|scope| {
            let workers = (0..workers).map(|_| scope.spawn(work)).collect::<Vec<_>>();
            workers
                .into_iter()
                .flat_map(|worker| worker.join().expect("a worker finishes"))
                .collect::<Vec<_>>()
        });
        open.sort();
        assert!(
            open.is_empty(),
            "{} of {} files leave a scope open:\n{}",
            open.len(),
            files.len(),
            open.join("\n")
        );
    }

    /// Add the Blood files below `directory` to `files`.
    fn collect(directory: &Path, files: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(directory).expect("the directory lists") {
            let entry = entry.expect("an entry reads");
            let path = entry.path();
            if entry.file_type().expect("an entry has a type").is_dir() {
                collect(&path, files);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "blood")
            {
                files.push(path);
            }
        }
    }
}
