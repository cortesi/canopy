//! Event-level tests of the fork's Obsidian syntax, for what HTML does not
//! show.
#![allow(missing_docs, clippy::tests_outside_test_module)]

use std::ops::Range;

use canopy_xmark::{CowStr, Event, Options, Parser, Tag, TagEnd, hide_comments};

/// Parse `text` as Canopy and fh read it, with source ranges.
fn events(text: &str) -> Vec<(Event<'static>, Range<usize>)> {
    let hidden = hide_comments(text, Options::obsidian());
    Parser::new_ext(&hidden, Options::obsidian())
        .into_offset_iter()
        .map(|(event, range)| (event.into_static(), range))
        .collect()
}

/// Parse `text` without ranges.
fn plain(text: &str) -> Vec<Event<'static>> {
    events(text).into_iter().map(|(event, _)| event).collect()
}

#[test]
fn a_trailing_block_id_names_its_block() {
    assert_eq!(
        plain("Para one ^p1\n"),
        [
            Event::Start(Tag::Paragraph),
            Event::Text("Para one".into()),
            Event::BlockId("p1".into()),
            Event::End(TagEnd::Paragraph),
        ]
    );
    let source = "- item a ^li\n- item b\n";
    let events = events(source);
    let (_, range) = events
        .iter()
        .find(|(event, _)| matches!(event, Event::BlockId(_)))
        .expect("a block id");
    assert_eq!(&source[range.clone()], "^li");
    assert!(
        events
            .iter()
            .any(|(event, _)| *event == Event::Text("item a".into()))
    );
}

#[test]
fn a_paragraph_of_only_an_id_names_the_block_before_it() {
    assert_eq!(
        plain("| a |\n| - |\n| 1 |\n\n^tab\n")
            .into_iter()
            .skip_while(|event| *event != Event::End(TagEnd::Table))
            .collect::<Vec<_>>(),
        [Event::End(TagEnd::Table), Event::BlockId("tab".into())]
    );
}

#[test]
fn a_heading_id_leaves_out_its_block_id() {
    let events = plain("## Head ^h\n");
    assert!(
        matches!(&events[0], Event::Start(Tag::Heading { id: Some(id), .. }) if &**id == "head"),
        "{events:?}"
    );
    assert!(events.contains(&Event::BlockId("h".into())), "{events:?}");
}

#[test]
fn ids_in_code_links_and_words_are_text() {
    for text in [
        "x^y and ^bad!\n",
        "see `code ^c`\n",
        "a [link ^l](x)\n",
        "word^w\n",
    ] {
        assert!(
            !plain(text)
                .iter()
                .any(|event| matches!(event, Event::BlockId(_))),
            "{text:?}"
        );
    }
}

#[test]
fn tags_start_words_and_respect_escapes_and_code() {
    let tags = |text: &str| {
        plain(text)
            .into_iter()
            .filter_map(|event| match event {
                Event::Hashtag(name) => Some(name.into_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        tags("Tags: #fixture, #project/garden, and #to-do.\n"),
        ["fixture", "project/garden", "to-do"]
    );
    assert!(tags("C#, issue #1, \\#escaped, `#code`, and https://x.org/#top\n").is_empty());
    assert_eq!(tags("#start of a line\n"), ["start"]);
    assert_eq!(tags("#my_tag_ stays whole\n"), ["my_tag_"]);
}

#[test]
fn repeated_heading_ids_count_each_base_on_its_own() {
    let mut source = String::from("# A\n\n# A-1\n\n");
    for _ in 2..=32 {
        source.push_str("# A\n\n");
    }
    source.push_str("# A-1\n\n# A\n");
    let ids: Vec<String> = plain(&source)
        .into_iter()
        .filter_map(|event| match event {
            Event::Start(Tag::Heading { id, .. }) => id.map(|id| id.into_string()),
            _ => None,
        })
        .collect();
    let mut expected = vec!["a".to_owned(), "a-1".to_owned()];
    expected.extend((2..=32).map(|suffix| format!("a-{suffix}")));
    expected.extend(["a-1-1".to_owned(), "a-33".to_owned()]);
    assert_eq!(ids, expected);
}

#[test]
fn a_row_says_how_many_cells_it_dropped() {
    let source = "| A | B |\n| - | - |\n| a | b | c | d |\n| e |\n";
    let events = events(source);
    let (event, range) = events
        .iter()
        .find(|(event, _)| matches!(event, Event::IgnoredCells(_)))
        .expect("dropped cells");
    assert_eq!(*event, Event::IgnoredCells(2));
    assert_eq!(&source[range.clone()], " c | d |");
    assert_eq!(
        events
            .iter()
            .filter(|(event, _)| matches!(event, Event::IgnoredCells(_)))
            .count(),
        1
    );
}

#[test]
fn every_reference_definition_keeps_its_span() {
    let source = "[a]: one\n[a]: two\n\n> [b]: three\n";
    let parser = Parser::new_ext(source, Options::obsidian()).into_offset_iter();
    let spans: Vec<&str> = parser
        .reference_definitions()
        .spans()
        .iter()
        .map(|span| source[span.clone()].trim_end())
        .collect();
    assert_eq!(spans, ["[a]: one", "[a]: two", "[b]: three"]);
    assert_eq!(parser.reference_definitions().iter().count(), 2);
}

#[test]
fn a_parse_past_its_limits_stops_and_says_so() {
    use canopy_xmark::{DefaultParserCallbacks, Limits};

    let parse = |text: &str, limits| {
        let mut events =
            Parser::new_with_limits(text, Options::obsidian(), limits, DefaultParserCallbacks)
                .into_offset_iter();
        let count = events.by_ref().count();
        (count, events.limit_hit())
    };
    let long = "para\n\n".repeat(100_000);
    let (count, hit) = parse(
        &long,
        Limits {
            max_items: 10,
            max_depth: 64,
        },
    );
    assert!(hit && count <= 10, "{count}");
    let (_, hit) = parse(
        "> > > deep\n",
        Limits {
            max_items: 100,
            max_depth: 2,
        },
    );
    assert!(hit);
    let (count, hit) = parse(
        "a *b*\n",
        Limits {
            max_items: 6,
            max_depth: 2,
        },
    );
    assert!(!hit && count == 6, "{count}");
}

#[test]
fn a_resumed_parse_matches_a_whole_one_from_its_start() {
    use canopy_xmark::{DefaultParserCallbacks, Limits};

    let text = "# Intro\n\nSee [the site][site] and a note.[^n]\n\n[site]: https://example.com\n\n[^n]: The note.\n\n# Intro\n\n## Later\n\nAgain [site], again[^n], and # Intro.\n\n# Intro\n";
    let from = text.find("## Later").expect("the resume point");
    let whole: Vec<_> = Parser::new_ext(text, Options::obsidian())
        .into_offset_iter()
        .map(|(event, range)| (event.into_static(), range))
        .collect();
    let mut first = Parser::new_ext(text, Options::obsidian()).into_offset_iter();
    first.by_ref().for_each(drop);
    let resume = first.resume().before(from);
    let resumed: Vec<_> = Parser::new_resumed(
        text,
        Options::obsidian(),
        Limits::NONE,
        from,
        &resume,
        DefaultParserCallbacks,
    )
    .into_offset_iter()
    .map(|(event, range)| (event.into_static(), range))
    .collect();
    let tail: Vec<_> = whole
        .into_iter()
        .filter(|(_, range)| range.start >= from)
        .collect();
    assert_eq!(resumed, tail);
    assert!(
        resumed.iter().any(|(event, _)| matches!(
            event,
            Event::Start(Tag::Heading { id: Some(id), .. }) if &**id == "intro-2"
        )),
        "{resumed:?}"
    );
}

#[test]
fn an_inline_footnote_is_a_reference_and_a_footnote_at_the_end() {
    let events = plain("Text^[an *inline* note] and^[two].\n\nAfter.\n");
    assert_eq!(
        events,
        [
            Event::Start(Tag::Paragraph),
            Event::Text("Text".into()),
            Event::FootnoteReference("inline-1".into()),
            Event::Text(" and".into()),
            Event::FootnoteReference("inline-2".into()),
            Event::Text(".".into()),
            Event::End(TagEnd::Paragraph),
            Event::Start(Tag::Paragraph),
            Event::Text("After.".into()),
            Event::End(TagEnd::Paragraph),
            Event::Start(Tag::FootnoteDefinition("inline-1".into())),
            Event::Start(Tag::Paragraph),
            Event::Text("an ".into()),
            Event::Start(Tag::Emphasis),
            Event::Text("inline".into()),
            Event::End(TagEnd::Emphasis),
            Event::Text(" note".into()),
            Event::End(TagEnd::Paragraph),
            Event::End(TagEnd::FootnoteDefinition),
            Event::Start(Tag::FootnoteDefinition("inline-2".into())),
            Event::Start(Tag::Paragraph),
            Event::Text("two".into()),
            Event::End(TagEnd::Paragraph),
            Event::End(TagEnd::FootnoteDefinition),
        ]
    );
    assert!(
        !plain("x^ [no] and ^[] and a^[open\n")
            .iter()
            .any(|event| matches!(event, Event::FootnoteReference(_)))
    );
}

#[test]
fn an_escaped_caret_opens_nothing() {
    for text in ["a \\^[note]\n", "\\^id\n", "a \\^id\n", "a \\#tag\n"] {
        assert!(
            !plain(text).iter().any(|event| matches!(
                event,
                Event::FootnoteReference(_) | Event::BlockId(_) | Event::Hashtag(_)
            )),
            "{text:?} {:?}",
            plain(text)
        );
    }
}

#[test]
fn an_escaped_bracket_in_an_inline_footnote_is_text() {
    for (text, note) in [
        ("a ^[b\\]] c\n", "b]"),
        ("a ^[b \\[*d*] c\n", "b [d"),
        ("a ^[b \\[\\] d] c\n", "b [] d"),
    ] {
        let events = plain(text);
        let start = events
            .iter()
            .position(|event| matches!(event, Event::Start(Tag::FootnoteDefinition(_))))
            .unwrap_or_else(|| panic!("{text:?} {events:?}"));
        let read: String = events[start..]
            .iter()
            .filter_map(|event| match event {
                Event::Text(text) => Some(&**text),
                _ => None,
            })
            .collect();
        assert_eq!(read, note, "{text:?} {events:?}");
    }
}

#[test]
fn a_backslash_escapes_one_character_before_an_inline_footnote() {
    for text in ["\\?^[note]\n", "\\$$^[note]\n", "a <!--\\-->^[note]\n"] {
        assert!(
            plain(text).contains(&Event::FootnoteReference("inline-1".into())),
            "{text:?} {:?}",
            plain(text)
        );
    }
}

#[test]
fn inline_footnotes_and_wikilink_labels_need_no_other_extension() {
    let footnotes = Options::ENABLE_FOOTNOTES | Options::ENABLE_INLINE_FOOTNOTES;
    assert!(
        Parser::new_ext("a ^[note]\n", footnotes)
            .any(|event| event == Event::FootnoteReference("inline-1".into()))
    );
    let wikilinks = Options::ENABLE_WIKILINKS | Options::ENABLE_OBSIDIAN_WIKILINKS;
    assert!(
        Parser::new_ext("[[Note#Heading]]\n", wikilinks)
            .any(|event| event == Event::Text("Note \u{203a} Heading".into()))
    );
}

#[test]
fn nested_inline_footnotes_are_numbered_after_the_ones_around_them() {
    let labels: Vec<_> = plain("a ^[b ^[c] d] e ^[f] ^[] ^[g\n")
        .into_iter()
        .filter_map(|event| match event {
            Event::Start(Tag::FootnoteDefinition(label)) => Some((true, label.to_string())),
            Event::FootnoteReference(label) => Some((false, label.to_string())),
            _ => None,
        })
        .collect();
    let labels: Vec<_> = labels
        .iter()
        .map(|(definition, label)| (*definition, label.as_str()))
        .collect();
    assert_eq!(
        labels,
        [
            (false, "inline-1"),
            (false, "inline-2"),
            (true, "inline-1"),
            (false, "inline-3"),
            (true, "inline-2"),
            (true, "inline-3"),
        ]
    );
}

#[test]
fn a_footnote_reference_takes_the_label_of_its_definition() {
    let events = plain("a[^Note]\n\n[^note]: b\n");
    assert!(
        events.contains(&Event::FootnoteReference("note".into())),
        "{events:?}"
    );
}

#[test]
fn a_label_holds_at_most_999_characters() {
    for (character, count, links) in [("a", 999, true), ("a", 1000, false), ("\u{e9}", 999, true)] {
        let label = character.repeat(count);
        let text = format!("[{label}]\n\n[{label}]: /url\n");
        let linked =
            Parser::new(&text).any(|event| matches!(event, Event::Start(Tag::Link { .. })));
        assert_eq!(linked, links, "{count} of {character}");
    }
}

#[test]
fn a_table_past_the_limit_of_filled_cells_ends_before_what_follows() {
    let row = |cell: &str| format!("{}|\n", format!("|{cell}").repeat(1000));
    let text = format!(
        "{}{}{}\nparagraph\n",
        row("a"),
        row("-"),
        "|x|\n".repeat(270)
    );
    let mut events = Parser::new_ext(&text, Options::ENABLE_TABLES)
        .into_offset_iter()
        .skip_while(|(event, _)| *event != Event::End(TagEnd::Table));
    let (_, table) = events.next().expect("a table");
    let (paragraph, rest) = events.next().expect("a paragraph after the table");
    assert_eq!(paragraph, Event::Start(Tag::Paragraph));
    assert_eq!(rest.start, table.end);
}

#[test]
fn a_container_opens_through_the_end_of_its_line() {
    let read = |text: &str| -> Vec<_> {
        Parser::new_ext(text, Options::ENABLE_CONTAINER_EXTENSIONS)
            .into_offset_iter()
            .map(|(event, range)| {
                assert!(text.get(range.clone()).is_some(), "{text:?} {range:?}");
                event.into_static()
            })
            .collect()
    };
    let expected = read("> ::: spoiler Title\n> text\n");
    for text in [
        "> ::: spoiler Title  \n> text\n",
        "> ::: spoiler Title\r\n> text\r\n",
    ] {
        assert_eq!(read(text), expected, "{text:?}");
    }
    read("::: note");
}

#[test]
fn every_task_item_starts_at_its_list_marker() {
    for (source, starts) in [
        ("- [ ] \n- [x] \n", [0, 7]),
        ("- [ ]\n\n- [x] done\n", [0, 7]),
        ("- [ ] open\n- [x]\n", [0, 11]),
    ] {
        let found: Vec<_> = events(source)
            .into_iter()
            .filter(|(event, _)| matches!(event, Event::Start(Tag::Item)))
            .map(|(_, range)| range.start)
            .collect();
        assert_eq!(found, starts, "{source:?}");
    }
}

#[test]
fn a_task_marker_that_ends_the_text_is_a_marker() {
    for (text, marker) in [
        ("- [ ]", Event::TaskListMarker(false)),
        ("- a\n- [x]", Event::TaskListMarker(true)),
        ("1. [/]", Event::TaskState('/')),
    ] {
        assert_eq!(plain(text), plain(&format!("{text}\n")), "{text:?}");
        assert!(plain(text).contains(&marker), "{text:?}");
    }
}

#[test]
fn a_comment_leaves_no_trace_in_a_callout_title() {
    let title = |text: &str| {
        plain(text)
            .into_iter()
            .find_map(|event| match event {
                Event::Start(Tag::Callout(callout)) => Some(callout.title),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no callout in {text:?}"))
            .map(CowStr::into_string)
    };
    assert_eq!(
        title("> [!note] Plan %%draft%% two\n").as_deref(),
        Some("Plan two")
    );
    assert_eq!(title("> [!note] Plan %%draft%%\n").as_deref(), Some("Plan"));
    for kept in ["A\tB", "A\u{a0}B"] {
        assert_eq!(title(&format!("> [!note] {kept}\n")).as_deref(), Some(kept));
        assert_eq!(
            title(&format!("> [!note] {kept} %%draft%%\n")).as_deref(),
            Some(kept)
        );
    }
    for hidden in [
        "%%a%%",
        "%%a%% %%b%%",
        "%%a%%\t%%b%%",
        "%%a%%\u{b}\u{c}%%b%%",
    ] {
        assert_eq!(title(&format!("> [!note] {hidden}\n")), None, "{hidden:?}");
    }
}

#[test]
fn an_escaped_pipe_in_a_table_labels_a_wikilink() {
    let targets = |text: &str| -> Vec<_> {
        plain(text)
            .into_iter()
            .filter_map(|event| match event {
                Event::Start(Tag::Link { dest_url, .. }) => Some((dest_url.into_string(), None)),
                Event::Start(Tag::Embed(embed)) => Some((embed.target.into_string(), embed.width)),
                _ => None,
            })
            .collect()
    };
    let row = "[[Note\\|label]] ![[a.png\\|100]]";
    let table = format!("| a |\n| - |\n| {row} |\n");
    assert_eq!(
        targets(&table),
        [("Note".to_owned(), None), ("a.png".to_owned(), Some(100))]
    );
    assert!(plain(&table).contains(&Event::Text("label".into())));
}

#[test]
fn a_finished_link_leaves_no_opener_that_drops_text() {
    for (source, kept) in [
        ("[![[a.png]]](u) rest", "a.png"),
        ("![[a.png]] and b](u) rest", "a.png"),
        ("![[b] c](u) de*f* g]] rest", "de"),
        ("![[b](u) c]] rest", "b"),
        ("[[a ![x ![b]] c](u) rest", "](u) rest"),
        ("[^1]: n\n\n![[^1] x]] rest", "![ x]] rest"),
    ] {
        let text: String = plain(source)
            .into_iter()
            .map(|event| match event {
                Event::Text(text) => text.into_string(),
                _ => String::new(),
            })
            .collect();
        assert!(text.contains(kept), "{source:?} {text:?}");
        assert!(text.ends_with(" rest"), "{source:?} {text:?}");
    }
    assert!(plain("[![[a.png]]](u)").iter().any(
        |event| matches!(event, Event::Start(Tag::Embed(embed)) if &*embed.target == "a.png")
    ));
}

#[test]
fn a_container_after_a_list_is_not_in_the_list() {
    for source in [
        "- a\n\n:::note\ntext\n:::\n",
        "- a\n:::note\ntext\n:::\n",
        "-\n\n:::note\ntext\n:::\n",
    ] {
        let events: Vec<_> = Parser::new_ext(source, Options::ENABLE_CONTAINER_EXTENSIONS)
            .filter(|event| {
                matches!(
                    event,
                    Event::Start(Tag::ContainerBlock(..)) | Event::End(TagEnd::List(_))
                )
            })
            .collect();
        assert!(
            matches!(events[..], [Event::End(_), Event::Start(_)]),
            "{source:?} {events:?}"
        );
    }
}
