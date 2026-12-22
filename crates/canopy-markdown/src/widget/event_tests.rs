//! The channel between a reader and its hosts.

use std::{cell::Cell, rc::Rc};

use canopy::{layout::LayoutOverride, runtime::TurnInput, testing::harness::Harness};

use super::{
    test_support::{builder, take_edits, take_follows, take_jumps, take_resources},
    *,
};
use crate::{
    executor::{ExecutorOptions, ManualExecutor, MarkdownExecutor},
    host::{ACTION_LIMIT, ResourceRequest},
};

/// A host that polls only when something wakes it, and counts its polls.
struct Host(Rc<Cell<usize>>);

impl Widget for Host {
    fn poll(&mut self, _: &mut dyn Context) -> Result<Option<Duration>> {
        self.0.set(self.0.get() + 1);
        Ok(None)
    }
}

/// A reader with two hosts beside it.
struct Bench {
    /// The reader to mount.
    reader: Option<Markdown>,
    /// The poll counters of the hosts.
    polls: [Rc<Cell<usize>>; 2],
}

impl Widget for Bench {
    fn layout(&self) -> Layout {
        Layout::fill().direction(Direction::Column)
    }
    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        if let Some(reader) = self.reader.take() {
            let node = ctx.add_child(ctx.node_id(), reader)?;
            ctx.set_layout_override(node, LayoutOverride::fill())?;
        }
        for polls in &self.polls {
            ctx.add_child(ctx.node_id(), Host(polls.clone()))?;
        }
        Ok(())
    }
}

/// A mounted [`Bench`], whose preparation work the test runs.
struct Rig {
    /// The harness, whose root is the bench.
    harness: Harness,
    /// The reader's preparation work.
    manual: ManualExecutor,
    /// The poll counters of the hosts.
    polls: [Rc<Cell<usize>>; 2],
}

impl Rig {
    /// Mount a reader over `text` that follows links at once.
    fn new(text: &str) -> Self {
        let (executor, manual) = MarkdownExecutor::manual(ExecutorOptions {
            worker_count: 1,
            ..ExecutorOptions::default()
        });
        let options = MarkdownOptions {
            executor,
            external_search: true,
            follow_links: true,
            coalesce: Duration::ZERO,
            ..MarkdownOptions::default()
        };
        let polls: [Rc<Cell<usize>>; 2] = Default::default();
        let harness = builder(Bench {
            reader: Some(Markdown::new(text.to_owned(), options).unwrap()),
            polls: polls.clone(),
        })
        .register::<Markdown>()
        .size(40, 8)
        .build()
        .unwrap();
        let mut rig = Self {
            harness,
            manual,
            polls,
        };
        // Every widget polls once as it mounts.
        for _ in 0..2 {
            rig.turn();
        }
        assert_eq!(rig.turn(), [false, false]);
        rig
    }

    /// Run `f` on the reader.
    fn reader<R>(&mut self, f: impl FnOnce(&mut Markdown, &mut dyn Context) -> Result<R>) -> R {
        self.harness.with_unique(f).unwrap()
    }

    /// Send events of `kinds` to host `index`.
    fn serve(&mut self, index: usize, kinds: &[EventKind]) -> ReaderEvents {
        let wake = self
            .harness
            .canopy
            .with_root_context(|ctx| {
                let host = ctx.children_of(ctx.node_id())[index + 1];
                ctx.with_widget_mut(host, |_: &mut Host, ctx| {
                    ctx.wake_handle(PollLifetime::Node)
                })
            })
            .unwrap();
        self.reader(|reader, _| Ok(reader.serve(kinds, wake)))
    }

    /// Run one turn, and return whether each host polled since the last.
    fn turn(&mut self) -> [bool; 2] {
        self.harness.canopy.turn(TurnInput::Wake).unwrap();
        self.polls.each_ref().map(|polls| polls.replace(0) > 0)
    }

    /// Run turns until the reader shows its text, and return whether each host
    /// polled.
    fn run(&mut self) -> [bool; 2] {
        let mut woken = [false; 2];
        for _ in 0..8 {
            self.harness.render().unwrap();
            self.manual.run_until_idle();
            for (woken, polled) in woken.iter_mut().zip(self.turn()) {
                *woken |= polled;
            }
        }
        assert!(self.reader(|reader, _| Ok(reader.ready())));
        woken
    }

    /// Put `text` at the start of the reader's text.
    fn edit(&mut self, text: &str) {
        self.reader(|reader, ctx| {
            let epoch = reader.epoch();
            reader.apply_edit(ctx, epoch, 0, 0, text.to_owned())
        });
    }

    /// Activate the next object of the document.
    fn activate_next(&mut self) {
        self.reader(|reader, ctx| {
            reader.next_object(ctx, 1)?;
            reader.activate(ctx)
        });
    }
}

/// Take the events that wait, and name each.
fn names(events: &ReaderEvents) -> Vec<String> {
    events
        .take()
        .into_iter()
        .map(|event| match event {
            ReaderEvent::Edit(edit) => format!("edit {}", edit.text),
            ReaderEvent::Follow(request) => format!("follow {}", request.link.path),
            ReaderEvent::Resource(request) => {
                format!("{:?} {}", request.kind, request.destination)
            }
            ReaderEvent::Jump(_) => "jump".into(),
        })
        .collect()
}

#[test]
fn each_host_takes_its_kinds_in_order_and_wakes_for_each_publication() {
    let mut rig = Rig::new("[next](other.md) and [far](#far)\n\n![a](a.png)\n\n# Far\n");
    let text = rig.serve(0, &[EventKind::Edit, EventKind::Jump]);
    let files = rig.serve(1, &[EventKind::Follow, EventKind::Resource]);
    assert_eq!(rig.run(), [true, true], "a layout");
    assert!(names(&text).is_empty());
    assert_eq!(names(&files), ["Link other.md", "Image a.png"]);

    // An event wakes its own host, and a layout wakes both.
    rig.edit("New ");
    assert_eq!(rig.turn(), [true, false], "an edit");
    assert_eq!(rig.run(), [true, true], "the layout of the edit");
    rig.activate_next();
    assert_eq!(rig.turn(), [false, true], "a followed link");
    rig.activate_next();
    assert_eq!(rig.turn(), [true, false], "a jump");
    assert_eq!(names(&text), ["edit New ", "jump"]);
    assert_eq!(names(&files), ["follow other.md"]);
    assert_eq!(rig.run(), [false, false], "nothing happens");

    rig.reader(|reader, ctx| reader.set_search(ctx, SearchQuery::literal("far"), Keep::Nothing));
    assert_eq!(rig.run(), [true, true], "matches");
    rig.reader(|reader, ctx| reader.set_view_type(ctx, ViewType::Source));
    assert_eq!(rig.run(), [true, true], "a change of view");
}

#[test]
fn a_host_wakes_while_it_holds_a_kind_and_takes_what_waits_after() {
    let mut rig = Rig::new("One.\n");
    let first = rig.serve(0, &[EventKind::Edit, EventKind::Jump]);
    rig.run();
    rig.edit("First ");
    let second = rig.serve(1, &[EventKind::Edit]);
    assert_eq!(rig.run(), [true, true], "the first host still takes jumps");
    let third = rig.serve(1, &[EventKind::Jump]);
    rig.edit("Second ");
    assert_eq!(rig.run(), [false, true], "the first host takes nothing");
    assert_eq!(rig.reader(|reader, _| Ok(reader.hosts.edits())), 2);
    assert_eq!(names(&first), ["edit First "]);
    assert_eq!(names(&second), ["edit Second "]);
    assert!(names(&third).is_empty());
}

#[test]
fn a_kind_without_a_host_is_no_capability() {
    for kept in [true, false] {
        let mut rig = Rig::new("[next](other.md) and [far](#far)\n\n# Far\n");
        let events = rig.serve(
            0,
            &[
                EventKind::Edit,
                EventKind::Follow,
                EventKind::Resource,
                EventKind::Jump,
            ],
        );
        let events = kept.then_some(events);
        assert_eq!(rig.run(), [kept, false]);
        assert_eq!(rig.reader(|reader, _| Ok(reader.resources_pending())), kept);
        rig.activate_next();
        rig.run();
        let (inspects, status) =
            rig.reader(|reader, _| Ok((reader.inspector_open(), reader.action_status())));
        assert_eq!(inspects, !kept);
        assert_eq!(status, if kept { "Following" } else { "" });
        rig.reader(|reader, ctx| reader.dismiss_inspector(ctx));
        rig.edit("New ");
        assert_eq!(
            rig.reader(|reader, _| Ok(reader.hosts.edits())),
            usize::from(kept)
        );
        assert!(rig.reader(|reader, _| Ok(reader.accepted_source().starts_with("New "))));
        // The link was followed for the text before the edit.
        if let Some(events) = events {
            assert_eq!(names(&events), ["Link other.md", "edit New "]);
        }
    }
}

#[test]
fn a_new_resource_host_is_asked_for_what_waits() {
    let text: String = (0..10).map(|n| format!("[[n{n}]]\n\n")).collect();
    let mut rig = Rig::new(&text);
    let first = rig.serve(0, &[EventKind::Resource]);
    rig.run();
    let asked = take_resources(&first);
    assert_eq!(asked.len(), 8, "a few requests wait at once");
    let second = rig.serve(1, &[EventKind::Resource]);
    assert_eq!(rig.turn(), [false, true]);
    let again = take_resources(&second);
    let destinations = |requests: &[ResourceRequest]| {
        requests
            .iter()
            .map(|request| request.destination.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(destinations(&again), destinations(&asked));
    assert!(
        again
            .iter()
            .all(|new| asked.iter().all(|old| new.id > old.id)),
        "no id is used again"
    );

    rig.reader(|reader, ctx| reader.reply(ctx, asked[0].id, Reply::Missing));
    assert!(!rig.reader(|reader, _| Ok(reader.link_missing("n0"))));
    assert!(take_resources(&second).is_empty());
    rig.reader(|reader, ctx| reader.reply(ctx, again[0].id, Reply::Missing));
    assert!(rig.reader(|reader, _| Ok(reader.link_missing("n0"))));
    assert_eq!(
        destinations(&take_resources(&second)),
        ["n8"],
        "an answer makes room"
    );
}

#[test]
fn copies_and_followed_links_share_a_bound() {
    let mut rig = Rig::new("Text.\n");
    let events = rig.serve(0, &[EventKind::Follow]);
    rig.run();
    let link = ResolvedLink::Local(LocalLink {
        path: "other.md".into(),
        fragment: None,
        wiki: false,
    });
    rig.reader(|reader, ctx| {
        reader.copy_source(ctx)?;
        for _ in 1..ACTION_LIMIT {
            assert!(reader.follow_link(ctx, &link)?);
        }
        assert!(reader.follow_link(ctx, &link).is_err());
        assert!(reader.copy_source(ctx).is_err());
        Ok(())
    });
    assert!(take_follows(&events).is_empty(), "the copy goes first");
    rig.run();
    let requests = take_follows(&events);
    assert_eq!(requests.len(), ACTION_LIMIT - 1);
    assert!(requests.is_sorted_by(|a, b| a.id < b.id));
    rig.reader(|reader, ctx| {
        // The copy that ended freed its slot.
        assert!(reader.follow_link(ctx, &link)?);
        assert!(reader.follow_link(ctx, &link).is_err());
        reader.reply(ctx, requests[0].id, Reply::Found)?;
        assert!(reader.follow_link(ctx, &link)?, "and so does a reply");
        Ok(())
    });
}

#[test]
fn the_oldest_jump_goes_first() {
    let mut rig = Rig::new("Text.\n");
    let events = rig.serve(0, &[EventKind::Edit, EventKind::Jump]);
    rig.edit("New ");
    rig.run();
    rig.reader(|reader, ctx| {
        let position = reader.position(ctx)?;
        for source_byte in 0..40 {
            reader.hosts.push(ReaderEvent::Jump(ReaderPosition {
                source_byte,
                ..position
            }))?;
        }
        Ok(())
    });
    let mut events = events.take().into_iter();
    assert!(matches!(events.next(), Some(ReaderEvent::Edit(_))));
    let bytes: Vec<usize> = events
        .map(|event| match event {
            ReaderEvent::Jump(position) => position.source_byte,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(bytes, (8..40).collect::<Vec<_>>());
}

#[test]
fn a_new_text_keeps_the_edits_that_wait_and_an_edit_the_resources_too() {
    for edit in [false, true] {
        let mut rig = Rig::new("[next](other.md) and [far](#far)\n\n# Far\n");
        let events = rig.serve(
            0,
            &[
                EventKind::Edit,
                EventKind::Follow,
                EventKind::Resource,
                EventKind::Jump,
            ],
        );
        rig.run();
        rig.edit("New ");
        rig.run();
        rig.activate_next();
        rig.activate_next();
        if edit {
            rig.edit("Next ");
            assert_eq!(names(&events), ["Link other.md", "edit New ", "edit Next "]);
        } else {
            rig.reader(|reader, ctx| {
                reader
                    .replace(
                        ctx,
                        DocumentInput::Complete("Other.\n".into()),
                        Keep::Nothing,
                    )
                    .map(drop)
            });
            assert_eq!(names(&events), ["edit New "]);
        }
        assert_eq!(rig.reader(|reader, _| Ok(reader.action_status())), "");
    }
}

#[test]
fn a_dispatch_that_fails_after_an_edit_keeps_its_event() {
    let mut rig = Rig::new("Text.\n");
    let events = rig.serve(0, &[EventKind::Edit]);
    rig.run();
    let failed = rig.harness.with_unique(|reader: &mut Markdown, ctx| {
        let epoch = reader.epoch();
        reader.apply_edit(ctx, epoch, 0, 0, "New ".into())?;
        Err::<(), _>(Error::app("something else failed"))
    });
    assert!(failed.is_err());
    assert!(rig.reader(|reader, _| Ok(reader.accepted_source().starts_with("New "))));
    let edits = take_edits(&events);
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].text, "New ");
}

#[test]
fn what_waits_outlives_the_reader() {
    let mut rig = Rig::new("[far](#far)\n\n# Far\n");
    let edits = rig.serve(0, &[EventKind::Edit]);
    let jumps = rig.serve(0, &[EventKind::Jump]);
    rig.run();
    rig.edit("New ");
    rig.run();
    rig.activate_next();
    rig.harness
        .canopy
        .with_root_context(|ctx| ctx.remove_subtree(ctx.children_of(ctx.node_id())[0]))
        .unwrap();
    assert_eq!(take_edits(&edits).len(), 1);
    assert_eq!(take_jumps(&jumps).len(), 1);
}
