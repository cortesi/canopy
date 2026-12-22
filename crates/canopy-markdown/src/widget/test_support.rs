//! Helpers that the reader's tests share. They reach the reader's private
//! fields, which the public `testing` module cannot.

use canopy::{
    Context, Register, Setup, Widget,
    error::Result,
    input::key::Key,
    layout::{Direction, Layout, LayoutOverride},
    runtime::PollLifetime,
    testing::harness::{Harness, HarnessBuilder},
};

use super::Markdown;
use crate::{
    BlockEdit, ReaderPosition,
    executor::ManualExecutor,
    host::{EventKind, FollowRequest, ReaderEvent, ReaderEvents, Reply, ResourceRequest},
};

/// A harness builder over `root` that runs the reader's default bindings.
/// The caller registers the types it mounts.
pub(super) fn builder<W: Widget + 'static>(root: W) -> HarnessBuilder<W> {
    Harness::builder(root).script("markdown-defaults", "markdown.default_bindings()")
}

/// Render, poll the reader, and render again. Painting alone does not poll.
pub(super) fn service(harness: &mut Harness) {
    harness.render().unwrap();
    harness
        .with_root_widget_context(|reader: &mut Markdown, ctx| {
            Widget::poll(reader, ctx).map(|_| ())
        })
        .unwrap();
    harness.render().unwrap();
}

/// Run the reader's work until it shows its document, and focus its view
/// unless an inspector covers it.
pub(super) fn settle(harness: &mut Harness, manual: &ManualExecutor) {
    for _ in 0..16 {
        service(harness);
        manual.run_until_idle();
        service(harness);
        if harness.with_root_widget(|reader: &mut Markdown| reader.ready()) {
            service(harness);
            harness
                .with_root_widget_context(|reader: &mut Markdown, ctx| {
                    if reader.inspector.is_none() {
                        ctx.set_focus(reader.navigation_node().unwrap())?;
                    }
                    Ok(())
                })
                .unwrap();
            return;
        }
    }
    let state = harness.with_root_widget(|reader: &mut Markdown| {
        format!(
            "view={:?}, accepted={}, displayed={}, dirty={}, failure={:?}, switching={}",
            reader.active,
            reader.accepted_revision(),
            reader.displayed_revision(),
            reader.submission.is_due(),
            reader.doc.failure,
            reader.doc.switching.is_some()
        )
    });
    panic!("the reader did not settle: {state}");
}

/// Run `f` on the reader.
pub(super) fn reader<R>(
    harness: &mut Harness,
    f: impl FnOnce(&mut Markdown, &mut dyn Context) -> Result<R>,
) -> R {
    harness.with_root_widget_context(f).unwrap()
}

/// Press `key` and service the reader.
pub(super) fn press(harness: &mut Harness, key: &str) {
    harness.key(Key::parse_spec(key).unwrap()).unwrap();
    service(harness);
}

/// Take events of `kinds` from the reader, whose own wake stands in for that
/// of a host.
pub(super) fn serve(harness: &mut Harness, kinds: &[EventKind]) -> ReaderEvents {
    reader(harness, |reader, ctx| {
        Ok(reader.serve(kinds, ctx.wake_handle(PollLifetime::Node)?))
    })
}

/// Take what waits in `events`, which are all of the kind that `pick` picks.
fn take<T>(events: &ReaderEvents, pick: impl Fn(ReaderEvent) -> Option<T>) -> Vec<T> {
    events
        .take()
        .into_iter()
        .map(|event| pick(event).expect("an event of another kind"))
        .collect()
}

/// Take the edits that wait, and nothing else.
pub(super) fn take_edits(events: &ReaderEvents) -> Vec<BlockEdit> {
    take(events, |event| match event {
        ReaderEvent::Edit(edit) => Some(edit),
        _ => None,
    })
}

/// Take the followed links that wait, and nothing else.
pub(super) fn take_follows(events: &ReaderEvents) -> Vec<FollowRequest> {
    take(events, |event| match event {
        ReaderEvent::Follow(request) => Some(request),
        _ => None,
    })
}

/// Take the jumps that wait, and nothing else.
pub(super) fn take_jumps(events: &ReaderEvents) -> Vec<ReaderPosition> {
    take(events, |event| match event {
        ReaderEvent::Jump(position) => Some(position),
        _ => None,
    })
}

/// Take the resource requests that wait, and nothing else.
pub(super) fn take_resources(events: &ReaderEvents) -> Vec<ResourceRequest> {
    take(events, |event| match event {
        ReaderEvent::Resource(request) => Some(request),
        _ => None,
    })
}

/// Answer the request of each id, in one call into the reader.
pub(super) fn answer(harness: &mut Harness, answers: impl IntoIterator<Item = (u64, Reply)>) {
    reader(harness, |reader, ctx| {
        for (id, reply) in answers {
            reader.reply(ctx, id, reply)?;
        }
        Ok(())
    });
}

/// Answer each resource request as found until the reader asks for nothing
/// more, and return the destinations that it asked for.
pub(super) fn drain_resources(harness: &mut Harness, events: &ReaderEvents) -> Vec<String> {
    let mut asked = Vec::new();
    loop {
        let requests = take_resources(events);
        if requests.is_empty() {
            return asked;
        }
        answer(
            harness,
            requests.iter().map(|request| (request.id, Reply::Found)),
        );
        asked.extend(requests.into_iter().map(|request| request.destination));
    }
}

/// Readers in a column, each filling its share.
pub(super) struct Readers {
    /// The readers to mount.
    pub(super) readers: Vec<Markdown>,
}

impl Widget for Readers {
    fn layout(&self) -> Layout {
        Layout::fill().direction(Direction::Column)
    }
    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        for reader in self.readers.drain(..) {
            let node = ctx.add_child(ctx.node_id(), reader)?;
            ctx.set_layout_override(node, LayoutOverride::fill())?;
        }
        Ok(())
    }
}

impl Register for Readers {
    fn register(setup: &mut Setup) -> Result<()> {
        Markdown::register(setup)
    }
}
