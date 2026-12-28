//! Operator-pending commands (`d`, `c`, `y`, `>`, `<`), WORD/paragraph/find
//! motions, quote/block text objects, visual selection parity, and standalone
//! normal edits (`r`, `X`, `s`, `S`, `J`, `~`).

use super::{
    keys::{in_root, run_keys},
    *,
};

/// Run `keys` on a vi editor of `text` starting at `(line, col)` with no
/// render.
fn run(text: &str, start: (usize, usize), keys: &str) -> Editor {
    let mut editor = Editor::new(text, EditorConfig::new().with_mode(EditMode::Vi));
    in_root(|ctx| {
        editor.set_cursor(ctx, TextPosition::new(start.0, start.1));
        run_keys(&mut editor, keys, ctx)
    });
    editor
}

#[test]
fn a_repeated_put_takes_the_present_register() {
    // Regression: `.` put the text of the first `p`, and yanked it again.
    let e = run("a\nb", (0, 0), "yypjyy.");
    assert_eq!(e.text(), "a\na\nb\nb");
    let e = run("a\nb", (0, 0), "yypjyy.p");
    assert_eq!(e.text(), "a\na\nb\nb\nb");
}

#[test]
fn delete_change_and_yank_compose_with_word_and_line_motions() {
    // dw deletes word and trailing blanks; cw preserves trailing space.
    let e = run("one two three", (0, 0), "dw");
    assert_eq!(e.text(), "two three");
    assert_eq!(e.cursor(), TextPosition::new(0, 0));

    let e = run("one two three", (0, 0), "cwONE<Esc>");
    assert_eq!(e.text(), "ONE two three");

    // cw on blanks changes only the blanks.
    let e = run("one   two", (0, 3), "cw-<Esc>");
    assert_eq!(e.text(), "one-two");

    // dw on the last word of a line does not eat the newline.
    let e = run("one two\nthree", (0, 4), "dw");
    assert_eq!(e.text(), "one \nthree");

    // de is inclusive; db is exclusive backward.
    let e = run("one two", (0, 0), "de");
    assert_eq!(e.text(), " two");
    let e = run("one two", (0, 4), "db");
    assert_eq!(e.text(), "two");

    // d$, d0, d^, dh, dl.
    let e = run("  hello world", (0, 8), "d$");
    assert_eq!(e.text(), "  hello ");
    let e = run("  hello world", (0, 8), "d0");
    assert_eq!(e.text(), "world");
    let e = run("  hello world", (0, 8), "d^");
    assert_eq!(e.text(), "  world");
    let e = run("abcd", (0, 2), "dh");
    assert_eq!(e.text(), "acd");
    let e = run("abcd", (0, 1), "dl");
    assert_eq!(e.text(), "acd");

    // yw + p yanks charwise and moves cursor to range start on backward yank.
    let e = run("alpha beta", (0, 0), "yw$p");
    assert_eq!(e.text(), "alpha betaalpha ");
    let e = run("alpha beta", (0, 6), "yb");
    assert_eq!(e.cursor(), TextPosition::new(0, 0));
}

#[test]
fn linewise_operators_and_wrapped_paragraphs() {
    // dj and dk are linewise even when paragraphs wrap across multiple rows.
    let config = EditorConfig::new().with_mode(EditMode::Vi);
    let mut harness = build_harness("hello world foo\nsecond line\nthird", config, 9, 6);
    harness.keys(['d', 'j']).unwrap();
    assert_eq!(editor_text(&mut harness), "third");
    harness.key('u').unwrap();
    assert_eq!(
        editor_text(&mut harness),
        "hello world foo\nsecond line\nthird"
    );

    // dg0 and dg$ act on the current display row.
    harness.key('j').unwrap(); // row 1: "world "
    harness.keys(['d', 'g', '$']).unwrap();
    assert_eq!(editor_text(&mut harness), "hello foo\nsecond line\nthird");

    // dk, dgg, dG, cj.
    let e = run("one\ntwo\nthree", (1, 1), "dk");
    assert_eq!(e.text(), "three");
    let e = run("one\ntwo\nthree", (1, 1), "dgg");
    assert_eq!(e.text(), "three");
    let e = run("one\ntwo\nthree", (1, 1), "dG");
    assert_eq!(e.text(), "one");
    let e = run("one\ntwo\nthree", (0, 1), "cjNEW<Esc>");
    assert_eq!(e.text(), "NEW\nthree");
}

#[test]
fn bigword_and_paragraph_motions_work_in_normal_visual_and_operator() {
    let text = "well-known https://example.com/a/b end";
    let e = run(text, (0, 0), "W");
    assert_eq!(e.cursor(), TextPosition::new(0, 11));
    let e = run(text, (0, 11), "E");
    assert_eq!(e.cursor(), TextPosition::new(0, 33));
    let e = run(text, (0, 35), "B");
    assert_eq!(e.cursor(), TextPosition::new(0, 11));

    // dW and cW on hyphenated / URL WORDs.
    let e = run(text, (0, 0), "dW");
    assert_eq!(e.text(), "https://example.com/a/b end");
    let e = run(text, (0, 11), "cWURL<Esc>");
    assert_eq!(e.text(), "well-known URL end");

    // Visual vW.
    let e = run("foo-bar baz", (0, 0), "vEd");
    assert_eq!(e.text(), " baz");

    // Paragraph motions { and }.
    let prose = "para one\nline two\n\npara two\nline four";
    let e = run(prose, (0, 0), "}");
    assert_eq!(e.cursor(), TextPosition::new(2, 0));
    let e = run(prose, (4, 2), "{");
    assert_eq!(e.cursor(), TextPosition::new(2, 0));
    let e = run(prose, (0, 0), "d}");
    assert_eq!(e.text(), "\npara two\nline four");
    let e = run(prose, (3, 0), "d}");
    assert_eq!(e.text(), "para one\nline two\n");
    let e = run(prose, (0, 0), "v}d");
    assert_eq!(e.text(), "para two\nline four");
}

#[test]
fn inline_find_motions_and_repeats() {
    let text = "a, b, c, d.";
    // Normal f, ;, ,
    let e = run(text, (0, 0), "f,");
    assert_eq!(e.cursor(), TextPosition::new(0, 1));
    let e = run(text, (0, 0), "f,;");
    assert_eq!(e.cursor(), TextPosition::new(0, 4));
    let e = run(text, (0, 0), "f,;,");
    assert_eq!(e.cursor(), TextPosition::new(0, 1));

    // Normal t and ; advancing past adjacent match.
    let e = run(text, (0, 0), "t,");
    assert_eq!(e.cursor(), TextPosition::new(0, 0));
    let e = run(text, (0, 0), "t,;");
    assert_eq!(e.cursor(), TextPosition::new(0, 3));

    // Backward F and T.
    let e = run(text, (0, 10), "F,");
    assert_eq!(e.cursor(), TextPosition::new(0, 7));
    let e = run(text, (0, 10), "T,");
    assert_eq!(e.cursor(), TextPosition::new(0, 8));

    // Operators dt., df,, ct,, dF,, dT,, d;.
    let e = run("hello, world.", (0, 0), "dt.");
    assert_eq!(e.text(), ".");
    let e = run("hello, world.", (0, 0), "df,");
    assert_eq!(e.text(), " world.");
    let e = run("hello, world.", (0, 0), "ct,hi<Esc>");
    assert_eq!(e.text(), "hi, world.");
    let e = run("a:b:c", (0, 4), "dF:");
    assert_eq!(e.text(), "a:bc");
    let e = run("a:b:c", (0, 4), "dT:");
    assert_eq!(e.text(), "a:b:c"); // cursor is right after ':' so T: lands on cursor -> empty
    let e = run("a:bc", (0, 3), "dT:");
    assert_eq!(e.text(), "a:c");

    // Visual vf, and vt.
    let e = run("alpha, beta.", (0, 0), "vf,d");
    assert_eq!(e.text(), " beta.");
    let e = run("alpha, beta.", (0, 0), "vt.cX<Esc>");
    assert_eq!(e.text(), "X.");

    // Miss leaves text untouched.
    let e = run("hello", (0, 0), "dtz");
    assert_eq!(e.text(), "hello");
    assert_eq!(e.cursor(), TextPosition::new(0, 0));
}

#[test]
fn text_objects_work_in_operator_pending_and_visual_modes() {
    // iw, aw, iW, aW, is, as, ip, ap.
    let e = run("one two three", (0, 5), "diw");
    assert_eq!(e.text(), "one  three");
    let e = run("one two three", (0, 5), "daw");
    assert_eq!(e.text(), "one three");
    let e = run("one well-known three", (0, 7), "ciWsimple<Esc>");
    assert_eq!(e.text(), "one simple three");
    let e = run("First one. Second two.", (0, 14), "dis");
    assert_eq!(e.text(), "First one. ");
    let e = run("a\nb\n\nc\nd", (0, 0), "dip");
    assert_eq!(e.text(), "\nc\nd");
    let e = run("a\nb\n\nc\nd", (0, 0), "dap");
    assert_eq!(e.text(), "c\nd");

    // Quotes: inside, before on line, escaped, empty "".
    let e = run(r#"say "hello \"world\"" now"#, (0, 7), r#"ci"hi<Esc>"#);
    assert_eq!(e.text(), r#"say "hi" now"#);
    let e = run("say 'hello' now", (0, 0), "di'");
    assert_eq!(e.text(), "say '' now");
    let e = run("say `code` now", (0, 6), "da`");
    assert_eq!(e.text(), "say now");
    let e = run(r#"x = """#, (0, 4), r#"ci"abc<Esc>"#);
    assert_eq!(e.text(), r#"x = "abc""#);
    let e = run(r#"x = """#, (0, 4), r#"di""#);
    assert_eq!(e.text(), r#"x = """#);

    // Delimiters: (), [], {}, nested, jump-forward, empty, multi-line, visual
    // expand.
    let e = run("fn(a, (b, c))", (0, 8), "di(");
    assert_eq!(e.text(), "fn(a, ())");
    let e = run("fn(a, (b, c))", (0, 8), "da)");
    assert_eq!(e.text(), "fn(a, )");
    let e = run("see [label](url)", (0, 0), "ci[link<Esc>");
    assert_eq!(e.text(), "see [link](url)");
    let e = run("see [label](url)", (0, 0), "ci(https://x<Esc>");
    assert_eq!(e.text(), "see [label](https://x)");
    let e = run("empty()", (0, 5), "ci(ok<Esc>");
    assert_eq!(e.text(), "empty(ok)");
    let e = run("{\n    a\n    b\n}", (1, 4), "di{");
    assert_eq!(e.text(), "{\n}");
    let e = run("((inner))", (0, 3), "vi(i(d");
    assert_eq!(e.text(), "()");
}

#[test]
fn standalone_normal_and_visual_edits() {
    // r<c> normal and visual (including multi-codepoint grapheme).
    let e = run("cat", (0, 0), "rb");
    assert_eq!(e.text(), "bat");
    assert_eq!(e.cursor(), TextPosition::new(0, 0));
    let e = run("e\u{301}x", (0, 0), "ra");
    assert_eq!(e.text(), "ax");
    let e = run("ab\ncd", (0, 0), "vjr*");
    assert_eq!(e.text(), "**\n*d");

    // X deletes char before cursor.
    let e = run("abcd", (0, 2), "X");
    assert_eq!(e.text(), "acd");
    assert_eq!(e.cursor(), TextPosition::new(0, 1));
    let e = run("abcd", (0, 0), "X");
    assert_eq!(e.text(), "abcd");

    // s substitutes char; S substitutes line.
    let e = run("cat", (0, 0), "sbr<Esc>");
    assert_eq!(e.text(), "brat");
    let e = run("one\ntwo", (0, 1), "Snew<Esc>");
    assert_eq!(e.text(), "new\ntwo");

    // J joins lines with single space, stripping leading blanks.
    let e = run("hello\n   world", (0, 0), "J");
    assert_eq!(e.text(), "hello world");
    assert_eq!(e.cursor(), TextPosition::new(0, 5));
    let e = run("hello \n  world", (0, 0), "J");
    assert_eq!(e.text(), "hello world");
    let e = run("hello\n", (0, 0), "J");
    assert_eq!(e.text(), "hello");

    // ~ toggles case in normal and visual.
    let e = run("aBc", (0, 0), "~~~");
    assert_eq!(e.text(), "AbC");
    let e = run("Hello World", (0, 0), "v$ ~");
    assert_eq!(e.text(), "hELLO wORLD");

    // >> and << and >j.
    let e = run("one\ntwo", (0, 0), ">>");
    assert_eq!(e.text(), "    one\ntwo");
    let e = run("    one\ntwo", (0, 0), "<<");
    assert_eq!(e.text(), "one\ntwo");
    let e = run("one\ntwo\nthree", (0, 0), ">j");
    assert_eq!(e.text(), "    one\n    two\nthree");
}

#[test]
fn dot_repeat_and_single_step_undo_cover_all_new_edits() {
    // dw + . + u.
    let e = run("one two three", (0, 0), "dw.");
    assert_eq!(e.text(), "three");
    let e = run("one two three", (0, 0), "dw.u");
    assert_eq!(e.text(), "two three");

    // ciw + . + single-step u.
    let e = run("foo bar baz", (0, 0), "ciwX<Esc>w.");
    assert_eq!(e.text(), "X X baz");
    let e = run("foo bar baz", (0, 0), "ciwX<Esc>u");
    assert_eq!(e.text(), "foo bar baz");

    // yw does NOT overwrite last edit for `.`.
    let e = run("one two three four", (0, 0), "dwyw.");
    assert_eq!(e.text(), "three four");

    // r, X, s, S, J, ~, >> all repeat with `.`.
    let e = run("aaaa", (0, 0), "rbl.");
    assert_eq!(e.text(), "bbaa");
    let e = run("abcd", (0, 3), "X.");
    assert_eq!(e.text(), "ad");
    let e = run("a\nb\nc", (0, 0), "J.");
    assert_eq!(e.text(), "a b c");
    let e = run("abc", (0, 0), "~.");
    assert_eq!(e.text(), "ABc");
    let e = run("one\ntwo", (0, 0), ">>j.");
    assert_eq!(e.text(), "    one\n    two");
}

#[test]
fn visual_motions_vw_vdollar_and_pending_cancellation() {
    // vw, v$, v0, v^ in visual mode.
    let e = run("  alpha beta gamma", (0, 2), "vwy");
    assert_eq!(e.cursor(), TextPosition::new(0, 2));
    let e = run("  alpha beta gamma", (0, 2), "v$d");
    assert_eq!(e.text(), "  ");

    // Invalid key after pending operator cancels without executing the key.
    let e = run("alpha beta", (0, 0), "dpx");
    assert_eq!(e.text(), "lpha beta"); // dp cancelled cleanly; x ran afterwards.
    let e = run("alpha beta", (0, 0), "d<Esc>l");
    assert_eq!(e.text(), "alpha beta");
    assert_eq!(e.cursor(), TextPosition::new(0, 1));
}

#[test]
fn read_only_allows_yank_and_finds_but_declines_all_edits() {
    let config = EditorConfig::new()
        .with_mode(EditMode::Vi)
        .with_interaction(Interaction::View);
    let mut editor = Editor::new("hello \"world\" foo\nbar", config);
    in_root(|ctx| run_keys(&mut editor, "dwciwX<Esc>rxXsSJ~>><<v~vr*f\"yi\"W}", ctx));
    assert_eq!(editor.text(), "hello \"world\" foo\nbar");
    assert_eq!(editor.buffer().revision(), 0);
}

#[test]
fn append_and_put_stay_in_the_line_of_the_cursor() {
    // Regression: on an empty line, and from the end of a line, `a` typed at
    // the start of the next line, and `p` put the text there.
    for (text, start, keys, expected) in [
        ("\nx", (0, 0), "aY<Esc>", "Y\nx"),
        ("\nx", (0, 0), "ifoo<Esc>abar<Esc>", "foobar\nx"),
        ("ab\n\ncd", (0, 0), "yljp", "ab\na\ncd"),
        ("ab\ncd", (0, 0), "ylA!<Esc>p", "ab!a\ncd"),
    ] {
        assert_eq!(
            run(text, start, keys).text(),
            expected,
            "{keys} on {text:?}"
        );
    }
}

#[test]
fn x_deletes_characters_and_no_line_breaks() {
    // Regression: `x` on an empty line, and again at the end of a line,
    // joined the next line. The outcomes are Neovim's.
    for (text, start, keys, expected, cursor) in [
        ("ab\n\nx", (1, 0), "x", "ab\n\nx", (1, 0)),
        ("ab\ncd", (0, 1), "xx", "\ncd", (0, 0)),
        ("ab\ncd", (0, 1), "x.x", "\ncd", (0, 0)),
        ("abc", (0, 2), "xp", "abc", (0, 2)),
    ] {
        let e = run(text, start, keys);
        assert_eq!(e.text(), expected, "{keys} on {text:?}");
        let cursor = TextPosition::new(cursor.0, cursor.1);
        assert_eq!(e.cursor(), cursor, "{keys} on {text:?}");
    }
}

#[test]
fn word_operators_take_the_last_character_of_the_text() {
    // Regression: `dw` and `de` did nothing there. The outcomes are Neovim's.
    for (text, start, keys, expected) in [
        ("foo b", (0, 4), "dw", "foo "),
        ("foo b", (0, 4), "dW", "foo "),
        ("foo bar", (0, 6), "de", "foo ba"),
        ("foo bar  ", (0, 6), "dE", "foo ba"),
        ("foo\n", (0, 2), "de", "fo"),
        ("foo b", (0, 4), "ceX<Esc>", "foo X"),
        ("foo b", (0, 4), "ywP", "foo bb"),
        ("", (0, 0), "dw", ""),
        ("", (0, 0), "de", ""),
    ] {
        assert_eq!(
            run(text, start, keys).text(),
            expected,
            "{keys} on {text:?}"
        );
    }
}

#[test]
fn an_exclusive_motion_to_the_start_of_a_line_keeps_the_break_before_it() {
    // Regression: `d}` and `db` joined two lines. The texts are Neovim's, and
    // so are the cursors, but for Esc, which keeps the cursor after the typing.
    for (text, start, keys, expected, cursor) in [
        ("ab cd\n\nx", (0, 3), "d}", "ab \n\nx", (0, 2)),
        ("ab cd\nef\n\nx", (0, 3), "d}", "ab \n\nx", (0, 2)),
        ("ab cd\n\nx", (0, 3), "c}X<Esc>", "ab X\n\nx", (0, 4)),
        ("foo bar\nbaz", (1, 0), "db", "foo \nbaz", (0, 3)),
        ("foo x\nbar", (1, 0), "db.", " \nbar", (0, 0)),
        ("foo x\n  \nbar", (2, 0), "dB", "foo \nbar", (0, 3)),
        ("foo bar\nbaz", (1, 0), "cbX<Esc>", "foo X\nbaz", (0, 5)),
        // From the indent of a line, the motion takes whole lines.
        ("  ab cd\nef\n\nx", (0, 2), "d}", "\nx", (0, 0)),
        ("  bar\nbaz", (1, 0), "db", "baz", (0, 0)),
        ("foo bar\n\nbaz", (2, 0), "db", "foo bar\nbaz", (1, 0)),
        // A motion that ends inside a line keeps its end.
        ("foo bar\n  baz", (1, 2), "db", "foo baz", (0, 4)),
        ("ab\n\ncd ef", (2, 3), "d{", "ab\nef", (1, 0)),
    ] {
        let e = run(text, start, keys);
        assert_eq!(e.text(), expected, "{keys} on {text:?}");
        let cursor = TextPosition::new(cursor.0, cursor.1);
        assert_eq!(e.cursor(), cursor, "{keys} on {text:?}");
    }
}

#[test]
fn a_put_leaves_the_cursor_on_the_new_text() {
    // Regression: the cursor went past the new text, so a second `p` put its
    // text after the next character or line. The outcomes are Neovim's.
    for (text, start, keys, expected, cursor) in [
        ("ab", (0, 0), "ylpp", "aaab", (0, 2)),
        ("abc\nxyz", (0, 2), "ylpp", "abccc\nxyz", (0, 4)),
        ("abc", (0, 0), "xpxp", "bca", (0, 2)),
        ("ab cd", (0, 0), "ywP", "ab ab cd", (0, 2)),
        ("a\nb", (0, 0), "yypp", "a\na\na\nb", (2, 0)),
        ("a\nb", (1, 0), "yyp.", "a\nb\nb\nb", (3, 0)),
        ("a\nb", (0, 0), "yyPP", "a\na\na\nb", (0, 0)),
        ("  a\nb", (0, 2), "yyp", "  a\n  a\nb", (1, 2)),
        // Text with a line break takes the cursor at its start.
        ("ab\ncd", (0, 1), "vjyp", "abb\ncd\ncd", (0, 2)),
        ("ab\ncd", (0, 1), "vjyP", "ab\ncdb\ncd", (0, 1)),
    ] {
        let e = run(text, start, keys);
        assert_eq!(e.text(), expected, "{keys} on {text:?}");
        let cursor = TextPosition::new(cursor.0, cursor.1);
        assert_eq!(e.cursor(), cursor, "{keys} on {text:?}");
    }
}

#[test]
fn a_change_that_covers_nothing_still_inserts() {
    // Regression: only `c$` and `cw` did, and after the others the typed text
    // ran as commands. The outcomes are Neovim's.
    for (text, start, keys, expected) in [
        ("  ab", (0, 2), "c^X<Esc>", "  Xab"),
        ("ab", (0, 0), "c0X<Esc>", "Xab"),
        ("ab", (0, 0), "chX<Esc>", "Xab"),
        ("ab", (0, 0), "cg0X<Esc>", "Xab"),
        ("ab", (0, 0), "cg^X<Esc>", "Xab"),
        ("ab", (0, 0), "c{X<Esc>", "Xab"),
        ("ab", (0, 1), "cTaX<Esc>", "aXb"),
        ("\nb", (0, 0), "clX<Esc>", "X\nb"),
        ("\nb", (0, 0), "cg$X<Esc>", "X\nb"),
        ("a\n", (1, 0), "c}X<Esc>", "a\nX"),
        ("a\n", (1, 0), "ceX<Esc>", "a\nX"),
        // A motion that fails cancels the change.
        ("ab", (0, 0), "cb", "ab"),
        ("ab", (0, 0), "cFa", "ab"),
        // A delete has nothing to do.
        ("  ab", (0, 2), "d^", "  ab"),
        ("ab", (0, 0), "dh", "ab"),
    ] {
        let e = run(text, start, keys);
        assert_eq!(e.text(), expected, "{keys} on {text:?}");
        assert_eq!(e.vi_mode(), Some(ViMode::Normal), "{keys} on {text:?}");
    }
}

#[test]
fn a_paragraph_operator_takes_the_last_character_of_the_text() {
    // Regression: `d}` did nothing there. The outcomes are Neovim's.
    for (text, start, keys, expected) in [
        ("a\nbc", (1, 1), "d}", "a\nb"),
        ("a\nbc", (1, 1), "c}X<Esc>", "a\nbX"),
        ("a\nbc", (1, 1), "y}P", "a\nbcc"),
        ("a\nb", (1, 0), "d}", "a\n"),
        ("a\n", (1, 0), "d}", "a\n"),
    ] {
        assert_eq!(
            run(text, start, keys).text(),
            expected,
            "{keys} on {text:?}"
        );
    }
}

#[test]
fn a_word_object_on_an_empty_line_keeps_the_line() {
    // Regression: `ciw` and `diw` there took the line break too, so the next
    // line joined the typed text. The outcomes are Neovim's.
    for (text, keys, expected) in [
        ("a\n\nb", "ciwX<Esc>", "a\nX\nb"),
        ("a\n\nb", "ciWX<Esc>", "a\nX\nb"),
        ("a\n\nb", "diw", "a\n\nb"),
        ("a\n\nb c", "daw", "a\n c"),
        ("a\n\nb c", "cawX<Esc>", "a\nX c"),
        ("a\n\n\nb", "cawX<Esc>", "a\nX\nb"),
    ] {
        assert_eq!(
            run(text, (1, 0), keys).text(),
            expected,
            "{keys} on {text:?}"
        );
    }
}

#[test]
fn the_delete_to_the_line_end_key_is_the_operator_with_its_motion() {
    // Regression: `D` left the cursor after the last character, so a second
    // one did nothing. The outcomes are Neovim's, and are those of `d$`.
    for (keys, expected, column) in [
        ("D", "ab", 1),
        ("DD", "a", 0),
        ("D.", "a", 0),
        ("Dp", "abc", 2),
        ("DP", "acb", 1),
    ] {
        for keys in [keys.to_string(), keys.replace('D', "d$")] {
            let e = run("abc", (0, 2), &keys);
            assert_eq!(e.text(), expected, "{keys}");
            assert_eq!(e.cursor(), TextPosition::new(0, column), "{keys}");
        }
    }
}

#[test]
fn an_exclusive_motion_from_an_indent_keeps_its_cursor() {
    // Regression: the operator takes whole lines there, and a yank and an undo
    // then went to column 0. The outcomes are Neovim's.
    let text = "  foo();\n  bar();\n\nx";
    let back = "  bar\nbaz";
    for (text, start, keys, expected, cursor) in [
        (text, (0, 2), "y}", text, (0, 2)),
        (text, (0, 1), "y}", text, (0, 1)),
        (back, (1, 0), "yb", back, (0, 2)),
        (back, (1, 0), "yB", back, (0, 2)),
        ("a\n  bar\nbaz", (2, 0), "yb", "a\n  bar\nbaz", (1, 2)),
        (text, (0, 2), "d}", "\nx", (0, 0)),
        (text, (0, 2), "d}u", text, (0, 2)),
        (text, (0, 1), "d}u", text, (0, 1)),
        (back, (1, 0), "db", "baz", (0, 0)),
        (back, (1, 0), "dbu", back, (0, 2)),
        (back, (1, 0), "dBu", back, (0, 2)),
        (back, (1, 0), "cbX<Esc>u", back, (0, 2)),
        (back, (1, 0), "ybP", "  bar\n  bar\nbaz", (0, 2)),
        (text, (0, 2), "d}P", text, (0, 2)),
    ] {
        let e = run(text, start, keys);
        assert_eq!(e.text(), expected, "{keys} on {text:?}");
        assert_eq!(
            e.cursor(),
            TextPosition::new(cursor.0, cursor.1),
            "{keys} on {text:?}"
        );
    }
}

#[test]
fn a_delete_of_a_word_object_over_empty_lines_leaves_none_of_them() {
    // Regression: `daw` left one of the empty lines. The outcomes are
    // Neovim's.
    for (text, start, keys, expected, cursor) in [
        ("a\n\n\nb", (1, 0), "daw", "a\nb", (1, 0)),
        ("a\n\n\nb", (1, 0), "daW", "a\nb", (1, 0)),
        ("foo\n   \n\nbar", (1, 0), "daw", "foo\nbar", (1, 0)),
        ("a\n\n   \n\nb", (1, 0), "daw", "a\nb", (1, 0)),
        ("a\n\n\nb", (1, 0), "dawP", "a\n\n\nb", (1, 0)),
        ("a\n\n\nb", (1, 0), "dawu", "a\n\n\nb", (1, 0)),
        ("a\n\n\n\n\nb", (1, 0), "daw.", "a\nb", (1, 0)),
        ("a\n\n\n  b", (1, 0), "daw", "a\n  b", (1, 0)),
        ("\n\n", (0, 0), "daw", "", (0, 0)),
        // With text before it, the object leaves the last line break.
        ("foo  \n\nb", (0, 3), "daw", "foo\nb", (0, 2)),
        // A yank leaves the text.
        ("a\n\n\nb", (1, 0), "yawP", "a\n\n\n\nb", (1, 0)),
    ] {
        let e = run(text, start, keys);
        assert_eq!(e.text(), expected, "{keys} on {text:?}");
        assert_eq!(
            e.cursor(),
            TextPosition::new(cursor.0, cursor.1),
            "{keys} on {text:?}"
        );
    }
}

#[test]
fn a_yank_or_change_of_an_object_that_covers_nothing_empties_the_register() {
    // Regression: it kept the old register. The outcomes are Neovim's, where
    // a delete does keep it.
    for (text, keys, yank) in [
        ("z", "xyiw", ""),
        ("z", "xyiW", ""),
        ("z", "xyis", ""),
        ("z", "xciwX<Esc>", ""),
        ("z", "xdiw", "z"),
        ("z", "xdis", "z"),
        ("a\n\nb", "yljyiw", ""),
        ("a\n\nb", "yljciwX<Esc>", ""),
        ("a\n\nb", "yljdiw", "a"),
    ] {
        assert_eq!(run(text, (0, 0), keys).yank, yank, "{keys} on {text:?}");
    }
}

#[test]
fn an_empty_line_put_after_an_empty_last_line_takes_the_cursor() {
    // Regression: the cursor stayed on the line before it. The outcomes are
    // Neovim's.
    for (text, start, keys, expected, line) in [
        ("\n", (0, 0), "ddp", "\n", 1),
        ("\n", (0, 0), "ddP", "\n", 0),
        ("\n\n", (0, 0), "yyGp", "\n\n\n", 3),
        ("\n\n", (0, 0), "yyGpp", "\n\n\n\n", 4),
        ("\n\n", (0, 0), "yjGp", "\n\n\n\n", 3),
        // Not on the last line, the empty line goes below the cursor.
        ("\n\n", (0, 0), "yyp", "\n\n\n", 1),
    ] {
        let e = run(text, start, keys);
        assert_eq!(e.text(), expected, "{keys} on {text:?}");
        assert_eq!(e.cursor(), TextPosition::new(line, 0), "{keys} on {text:?}");
    }
}

#[test]
fn lines_put_after_the_last_line_add_only_themselves() {
    // Regression: the put added an empty line after them, or took the place of
    // an empty last line. The outcomes are Neovim's.
    for (text, start, keys, expected, cursor) in [
        ("a\nb", (0, 0), "ddp", "b\na", (1, 0)),
        ("a\nb", (0, 0), "ddpu", "b", (0, 0)),
        ("a\nb", (0, 0), "ddpp", "b\na\na", (2, 0)),
        ("a\n", (0, 0), "yyGp", "a\n\na", (2, 0)),
        ("a\n", (0, 0), "yyGpu", "a\n", (1, 0)),
        ("a\n", (1, 0), "yyp", "a\n\n", (2, 0)),
        ("a\n", (0, 0), "yjp", "a\na\n\n", (1, 0)),
        ("\na", (1, 0), "dbp", "a\n", (1, 0)),
        ("\na", (1, 0), "dbpu", "a", (0, 0)),
    ] {
        let e = run(text, start, keys);
        assert_eq!(e.text(), expected, "{keys} on {text:?}");
        assert_eq!(
            e.cursor(),
            TextPosition::new(cursor.0, cursor.1),
            "{keys} on {text:?}"
        );
    }
    // The lines keep the kind of line break that they had.
    let e = run("a\r\nb", (0, 0), "ddp");
    assert_eq!(e.text(), "b\r\na");
    let e = run("a\r\nb", (0, 0), "yyP");
    assert_eq!(e.text(), "a\r\na\r\nb");
}
