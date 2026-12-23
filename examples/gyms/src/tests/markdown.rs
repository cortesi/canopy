use std::time::Duration;

use canopy::{
    Register,
    error::Result,
    geom::Size,
    testing::{harness::Harness, luau::assert_typechecks},
};
use canopy_markdown::{Markdown, ViewType};

use super::{Mount, root_harness};
use crate::markdown::{EXACT_SOURCE, FIXTURE, MarkdownGym, ReaderSlot, binding_setup};

fn gym() -> Result<Harness> {
    let mut harness = root_harness(
        MarkdownGym::new(),
        |b| binding_setup(b.configure(MarkdownGym::register)),
        Size::new(80, 24),
        Mount::Wrap,
    )?;
    ready(&mut harness)?;
    harness.with_unique(|gym: &mut MarkdownGym, ctx| gym.focus_reader(ctx))?;
    Ok(harness)
}
fn ready(h: &mut Harness) -> Result<()> {
    h.wait_until(Duration::from_secs(5), |h| {
        h.with_unique(|gym: &mut MarkdownGym, ctx| gym.ready(ctx))
    })
}
fn reader<R>(
    h: &mut Harness,
    f: impl FnOnce(&mut Markdown, &mut dyn canopy::Context) -> Result<R>,
) -> Result<R> {
    h.with_unique(|_: &mut MarkdownGym, ctx| ctx.with_slot::<ReaderSlot, _>(ctx.node_id(), f))
}

#[test]
fn controlled_stream_keeps_epoch_and_focus_while_source_and_rendered_publish() -> Result<()> {
    let mut h = gym()?;
    h.with_unique(|gym: &mut MarkdownGym, ctx| gym.begin_stream(ctx))?;
    ready(&mut h)?;
    let epoch = reader(&mut h, |md, _| Ok(md.epoch()))?;
    for _ in 0..3 {
        h.with_unique(|gym: &mut MarkdownGym, ctx| gym.append_chunk(ctx))?;
        ready(&mut h)?;
    }
    let metrics = reader(&mut h, |md, ctx| {
        Ok(format!(
            "view={:?}, position={:?}",
            md.navigation_node().and_then(|node| ctx.view_of(node)),
            md.position(ctx)?
        ))
    })?;
    assert!(
        h.tbuf().contains_text("| Phase |"),
        "{metrics}\n{}",
        h.screen()
    );
    assert_eq!(reader(&mut h, |md, _| Ok(md.epoch()))?, epoch);
    reader(&mut h, |md, ctx| md.set_view_type(ctx, ViewType::Source))?;
    ready(&mut h)?;
    h.with_unique(|gym: &mut MarkdownGym, ctx| gym.append_chunk(ctx))?;
    ready(&mut h)?;
    reader(&mut h, |md, ctx| md.set_view_type(ctx, ViewType::Rendered))?;
    ready(&mut h)?;
    assert_eq!(reader(&mut h, |md, _| Ok(md.epoch()))?, epoch);
    assert!(h.with_unique(|gym: &mut MarkdownGym, ctx| gym.focused(ctx))?);
    h.with_unique(|gym: &mut MarkdownGym, ctx| gym.abort(ctx))?;
    ready(&mut h)?;
    assert!(h.tbuf().contains_text("aborted"));
    Ok(())
}

#[test]
fn exact_source_copy_reaches_the_desktop_log() -> Result<()> {
    let mut h = gym()?;
    h.with_unique(|gym: &mut MarkdownGym, ctx| gym.exact_source(ctx))?;
    ready(&mut h)?;
    reader(&mut h, |md, ctx| md.copy_source(ctx))?;
    h.wait_until(Duration::from_secs(5), |h| {
        Ok(!h.canopy.desktop_log().copied.is_empty())
    })?;
    assert_eq!(h.canopy.desktop_log().copied, [EXACT_SOURCE.into()]);
    Ok(())
}

#[test]
fn link_inspector_opens_only_on_request_and_restores_focus() -> Result<()> {
    let mut h = gym()?;
    reader(&mut h, |md, ctx| md.activate(ctx))?;
    h.render()?;
    assert!(h.with_unique(|gym: &mut MarkdownGym, ctx| gym.inspector_open(ctx))?);
    assert!(h.canopy.desktop_log().opened.is_empty());
    h.script("canopy.send_key('Ctrl+o')")?;
    h.wait_until(Duration::from_secs(5), |h| {
        Ok(!h.canopy.desktop_log().opened.is_empty())
    })?;
    assert_eq!(
        h.canopy.desktop_log().opened,
        ["https://example.com/releases?channel=stable#notes"]
    );
    h.script("canopy.send_key('Escape')")?;
    h.wait_until(Duration::from_secs(5), |h| {
        h.with_unique(|gym: &mut MarkdownGym, ctx| Ok(!gym.inspector_open(ctx)?))
    })?;
    assert!(h.with_unique(|gym: &mut MarkdownGym, ctx| gym.focused(ctx))?);
    Ok(())
}

#[test]
fn fixture_contains_release_acceptance_cases_and_tiny_viewports_settle() -> Result<()> {
    for required in [
        "```rust,ignore",
        "| Stage |",
        "> [!NOTE]",
        "> [!info]",
        "> [!question]-",
        "> > [!danger]",
        "> [!UNKNOWN]",
        "> ```text",
        "> | Quoted |",
        "[^one]",
        "![Local architecture",
        "<details>",
        "hidden-card-needle",
        "👩‍💻",
    ] {
        assert!(FIXTURE.contains(required));
    }
    // One consecutive run holds every heading level, so they compare together.
    let run = &FIXTURE[FIXTURE.find("\n# Heading weights").expect("heading run")..];
    for level in 2..=6 {
        assert!(run.contains(&format!("\n{} ", "#".repeat(level))));
    }
    let mut h = gym()?;
    for size in [
        Size::new(40, 12),
        Size::new(1, 1),
        Size::new(0, 0),
        Size::new(110, 36),
    ] {
        h.canopy.set_screen_size(size)?;
        h.render()?;
        if size.w > 1 {
            ready(&mut h)?;
        }
    }
    assert!(h.tbuf().contains_text("A reader for"));
    Ok(())
}

#[test]
fn glyph_toggle_remounts_the_reader_with_focus() -> Result<()> {
    let mut h = gym()?;
    h.script("canopy.send_key('p'); canopy.send_key('g')")?;
    ready(&mut h)?;
    assert!(h.tbuf().contains_text("ASCII"));
    assert!(h.with_unique(|gym: &mut MarkdownGym, ctx| gym.focused(ctx))?);
    Ok(())
}

#[test]
fn menu_keys_reach_the_gym_from_both_views() -> Result<()> {
    let mut h = gym()?;
    for view in [ViewType::Rendered, ViewType::Source] {
        reader(&mut h, |md, ctx| md.set_view_type(ctx, view))?;
        ready(&mut h)?;
        h.with_unique(|gym: &mut MarkdownGym, ctx| gym.focus_reader(ctx))?;
        for (keys, status) in [
            ("ss", "receiving 1/6"),
            ("a", "receiving 2/6"),
            ("sa", "receiving 3/6"),
            ("sx", "aborted"),
            ("de", "exact CRLF fixture"),
            ("df", "complete fixture"),
        ] {
            for key in keys.chars() {
                h.script(&format!("canopy.send_key('{key}')"))?;
            }
            ready(&mut h)?;
            assert!(
                h.tbuf().contains_text(status),
                "{view:?} {keys}\n{}",
                h.screen()
            );
        }
    }
    Ok(())
}

#[test]
fn help_opens_from_the_table_inspector() -> Result<()> {
    let mut h = gym()?;
    for _ in 0..5 {
        reader(&mut h, |md, ctx| md.next_object(ctx, 1))?;
    }
    reader(&mut h, |md, ctx| md.activate(ctx))?;
    h.wait_until(Duration::from_secs(5), |h| {
        h.with_unique(|gym: &mut MarkdownGym, ctx| gym.inspector_ready(ctx))
    })?;
    h.render()?;
    assert_eq!(
        h.find_nodes("**/markdown_inspector/**/table_view")?.len(),
        1
    );
    h.script("canopy.send_key('Ctrl+g')")?;
    h.render()?;
    assert!(
        h.tbuf().contains_text("Keyboard shortcuts"),
        "{}",
        h.screen()
    );
    Ok(())
}

/// The declared records and the encoded values come from the same structs. So
/// the typechecker takes each path that a script reads, and refuses a wrong
/// one.
#[test]
fn a_script_reads_the_declared_fields_of_each_window() -> Result<()> {
    let mut h = gym()?;
    h.with_unique(|gym: &mut MarkdownGym, ctx| gym.search(ctx, "reader".into()))?;
    ready(&mut h)?;
    let script = r#"
        local reader = assert(canopy.find_node("**/markdown"))
        local state: MarkdownState = canopy.run(command.markdown.state(), reader)
        local lifecycle: "receiving" | "finishing" | "complete" | "aborted" = state.lifecycle.state
        canopy.assert(lifecycle == "complete" and state.follow == "paused")
        local bytes = assert(state.displayed_source_range)
        canopy.assert(bytes.start == 0 and bytes["end"] == state.accepted_bytes)
        canopy.assert(assert(state.coverage.search).complete)
        canopy.assert(state.block == nil and state.inspector == nil)

        local objects: ObjectWindow = canopy.run(command.markdown.object_window(0, 1), reader)
        local link = objects.items[1]
        canopy.assert(objects.next == 1 and link.kind == "link")
        canopy.assert(link.source.start < link.source["end"] and link.destination ~= nil)

        local matches: SearchWindow = canopy.run(command.markdown.search_window(0, 1), reader)
        local found = matches.items[1]
        canopy.assert(matches.mode == "literal" and matches.case == "sensitive")
        canopy.assert(found.address.kind == "unit" and found.address.unit_id ~= nil)
        canopy.assert(assert(found.char_range).start >= 0)
    "#;
    assert_typechecks(&mut h.canopy, "windows.luau", script)?;
    h.script(script)?;
    for wrong in [
        "command.markdown.state(), reader).anchor.byte",
        "command.markdown.object_window(0, 1), reader).items[1].source.first",
        "command.markdown.search_window(0, 1), reader).coverage.done",
    ] {
        let source = format!(
            r#"local reader = assert(canopy.find_node("**/markdown"))
            return canopy.run({wrong}"#
        );
        let checked = h.canopy.check_script("wrong.luau", &source)?;
        assert!(checked.has_errors(), "{wrong} has no error");
    }
    Ok(())
}

#[test]
fn a_match_in_the_source_view_has_an_address_of_the_same_shape() -> Result<()> {
    let mut h = gym()?;
    h.with_unique(|gym: &mut MarkdownGym, ctx| gym.search(ctx, "reader".into()))?;
    reader(&mut h, |md, ctx| md.set_view_type(ctx, ViewType::Source))?;
    ready(&mut h)?;
    h.script(
        r#"
        local reader = assert(canopy.find_node("**/markdown"))
        local matches = canopy.run(command.markdown.search_window(0, 1), reader)
        local found = matches.items[1]
        canopy.assert(matches.view == "source" and found.address.kind == "source_bytes")
        canopy.assert(found.address.unit_id == nil and found.char_range == nil)
        "#,
    )
}
