//! What passes between a reader and its hosts.
//!
//! A host takes some kinds of [`ReaderEvent`] with
//! [`Markdown::serve`](crate::Markdown::serve), and answers the requests among
//! them with a [`Reply`]. The reader copies, and opens URLs, itself.

use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    rc::{Rc, Weak},
    sync::Arc,
};

use canopy_widgets::image::RgbaImage;

use crate::{BlockEdit, ReaderPosition, document::LocalLink};

/// Copies in preparation and followed links awaiting a reply at most,
/// together.
pub(crate) const ACTION_LIMIT: usize = 16;

/// Something that happened in a reader, or that it asks of its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReaderEvent {
    /// The reader's text changed. A host that holds a copy of the text applies
    /// each edit to it, in order, before it reads the copy again.
    Edit(BlockEdit),
    /// The user followed a link to a document of the host's own, which the
    /// host finds. The reader waits for its [`Reply`].
    Follow(FollowRequest),
    /// The document needs a resource, which the host supplies in its
    /// [`Reply`].
    Resource(ResourceRequest),
    /// The reader jumped within its document, to a fragment, a heading, a
    /// block, or a footnote. The position is the one that it left, for the
    /// host's own history.
    Jump(ReaderPosition),
}

impl ReaderEvent {
    /// The kind of the event.
    pub(crate) fn kind(&self) -> EventKind {
        match self {
            Self::Edit(_) => EventKind::Edit,
            Self::Follow(_) => EventKind::Follow,
            Self::Resource(_) => EventKind::Resource,
            Self::Jump(_) => EventKind::Jump,
        }
    }
}

/// A kind of [`ReaderEvent`], which one host at a time takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventKind {
    /// Edits of the text. Without a host, the text changes and the reader
    /// records nothing.
    Edit,
    /// Followed local links. Without a host, a local link opens the
    /// inspector.
    Follow,
    /// Resources of the document. Without a host, image and embed blocks show
    /// their text, and every link shows alike.
    Resource,
    /// Jumps within the document.
    Jump,
}

/// A local link that the user followed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FollowRequest {
    /// Identifier that the reply names; never reused.
    pub id: u64,
    /// The document epoch at activation.
    pub epoch: u64,
    /// The document of the host's own that the link names.
    pub link: LocalLink,
}

/// What a resource request asks the host for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResourceKind {
    /// An image an image block shows.
    Image,
    /// The text of a note an embed shows; the reader takes the section its
    /// anchor names.
    Note,
    /// Whether a local link names anything, so a link that names nothing can
    /// show faint.
    Link,
}

/// A resource the document needs from the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceRequest {
    /// Identifier that the reply names; never reused.
    pub id: u64,
    /// The document epoch that needs it.
    pub epoch: u64,
    /// The document of the host's own that holds it.
    pub target: LocalLink,
    /// The link destination as the document writes it. A host picks it with
    /// [`Markdown::recheck_resources`](crate::Markdown::recheck_resources).
    pub destination: String,
    /// What the reader asks for.
    pub kind: ResourceKind,
}

/// The host's answer to a followed link or a resource request.
#[derive(Clone, Debug)]
pub enum Reply {
    /// What the request names exists. A followed link shows, and a checked
    /// link is live. It gives an image or a note nothing to show.
    Found,
    /// Nothing has the name in the request. A followed link shows an error,
    /// and a checked link shows faint.
    Missing,
    /// The image, which the host bounds in size.
    Image(Arc<RgbaImage>),
    /// The note's text, which the host bounds in size.
    Text(String),
    /// The host's policy declined, and why. A followed link shows a warning.
    Refused(String),
    /// The host tried and failed, and why. A followed link shows an error.
    Failed(String),
}

/// Events that wait for their host, oldest first.
pub(crate) type Queue = RefCell<VecDeque<ReaderEvent>>;

/// A host's end of a reader. The reader sends its kinds of event for as long
/// as the host keeps it.
#[derive(Debug)]
#[must_use = "the reader sends events only while its host keeps this"]
pub struct ReaderEvents {
    /// The events that the host has not taken.
    queue: Rc<Queue>,
}

impl ReaderEvents {
    /// Make a host's end with no events, and the reader's end of its queue.
    pub(crate) fn pair() -> (Self, Weak<Queue>) {
        let queue = Rc::<Queue>::default();
        let reader = Rc::downgrade(&queue);
        (Self { queue }, reader)
    }

    /// Take the events that wait, oldest first.
    pub fn take(&self) -> Vec<ReaderEvent> {
        self.queue.take().into()
    }
}

/// Where a copy or a followed link stands.
#[derive(Debug)]
enum Stage {
    /// A worker prepares the text of a copy.
    Copying,
    /// A followed link waits for the copies before it.
    Held(FollowRequest),
    /// A host has a followed link, and owes its reply.
    Sent {
        /// The path that the link names.
        path: String,
        /// The queue of the host. The link ends with it.
        host: Weak<Queue>,
    },
}

impl Stage {
    /// Whether the action can still end by itself: a link that was sent to a
    /// host that went away gets no reply.
    fn goes_on(&self) -> bool {
        match self {
            Self::Copying | Self::Held(_) => true,
            Self::Sent { host, .. } => host.strong_count() > 0,
        }
    }
}

/// The copies that the reader prepares and the links that its host follows,
/// under one bound.
#[derive(Default)]
pub(crate) struct Requests {
    /// Each action that has not ended, in activation order, by its id.
    pending: BTreeMap<u64, Stage>,
}

impl Requests {
    /// Whether the bound admits another action.
    pub fn admits(&mut self) -> bool {
        self.pending.retain(|_, stage| stage.goes_on());
        self.pending.len() < ACTION_LIMIT
    }

    /// Start copy `id`.
    pub fn copy(&mut self, id: u64) {
        self.pending.insert(id, Stage::Copying);
    }

    /// Start to follow a link, which waits for [`Self::send`].
    pub fn follow(&mut self, request: FollowRequest) {
        self.pending.insert(request.id, Stage::Held(request));
    }

    /// End copy `id`. Returns false if a replacement of the document canceled
    /// the copy before, so it must not take effect.
    pub fn release(&mut self, id: u64) -> bool {
        self.pending.remove(&id).is_some()
    }

    /// Return the followed links to send to the host with the queue `host`,
    /// each once, in activation order. A copy holds back the links after it: a
    /// host replaces the document to follow a link, which would cancel the
    /// copy that the user made before. Without a host, the links end.
    pub fn send(&mut self, host: Option<Weak<Queue>>) -> Vec<FollowRequest> {
        let served = host.is_some();
        // The queue of no host makes a link end.
        let host = host.unwrap_or_default();
        let mut requests = Vec::new();
        for stage in self.pending.values_mut() {
            let request = match stage {
                Stage::Copying => break,
                Stage::Sent { .. } => continue,
                Stage::Held(request) => request.clone(),
            };
            *stage = Stage::Sent {
                path: request.link.path.clone(),
                host: host.clone(),
            };
            requests.extend(served.then_some(request));
        }
        requests
    }

    /// End followed link `id` with its reply, and return the path that it
    /// names. A second reply, one for a canceled link, and one from a host
    /// that dropped its [`ReaderEvents`] return `None`.
    pub fn complete(&mut self, id: u64) -> Option<String> {
        match self.pending.get(&id)? {
            stage @ Stage::Sent { .. } if stage.goes_on() => {}
            _ => return None,
        }
        match self.pending.remove(&id)? {
            Stage::Sent { path, .. } => Some(path),
            Stage::Copying | Stage::Held(_) => None,
        }
    }

    /// What the latest action that goes on does, or `None` when every action
    /// ended.
    pub fn progress(&self) -> Option<&'static str> {
        let stage = self.pending.values().rev().find(|stage| stage.goes_on())?;
        Some(match stage {
            Stage::Copying => "Copying",
            Stage::Held(_) | Stage::Sent { .. } => "Following",
        })
    }

    /// Cancel every action at document replacement.
    pub fn replace(&mut self) {
        self.pending.clear();
    }

    /// Cancel the followed links at an edit of the text. A copy goes on,
    /// because it holds the text that the user copied.
    pub fn edit(&mut self) {
        self.pending
            .retain(|_, stage| matches!(stage, Stage::Copying));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Something that happens to the requests of a reader with a host.
    type Apply = fn(&mut Requests, &Weak<Queue>);

    /// A request `id` to follow a link to `path`.
    fn follow(id: u64, path: &str) -> FollowRequest {
        FollowRequest {
            id,
            epoch: 1,
            link: LocalLink {
                path: path.into(),
                fragment: None,
                wiki: false,
            },
        }
    }

    #[test]
    fn a_copy_holds_back_the_links_after_it() {
        let (_events, host) = ReaderEvents::pair();
        let mut requests = Requests::default();
        requests.follow(follow(1, "before"));
        requests.copy(2);
        requests.follow(follow(3, "after"));
        let send = |requests: &mut Requests| requests.send(Some(host.clone()));
        assert_eq!(send(&mut requests), [follow(1, "before")]);
        assert!(send(&mut requests).is_empty(), "the copy goes on");
        assert!(requests.release(2));
        assert!(!requests.release(2), "a copy ends once");
        assert_eq!(send(&mut requests), [follow(3, "after")]);
        assert!(send(&mut requests).is_empty(), "each link goes once");
    }

    #[test]
    fn each_event_moves_each_stage() {
        // The stages: a copy, a held link, a sent link, and none.
        let stage = |requests: &Requests| match requests.pending.get(&1) {
            None => "ended",
            Some(Stage::Copying) => "copying",
            Some(Stage::Held(_)) => "held",
            Some(Stage::Sent { .. }) => "sent",
        };
        let events: [(&str, Apply); 6] = [
            ("send", |requests, host| {
                requests.send(Some(host.clone()));
            }),
            ("send to nobody", |requests, _| {
                assert!(requests.send(None).is_empty());
                assert!(requests.admits());
            }),
            ("complete", |requests, _| {
                requests.complete(1);
            }),
            ("replace", |requests, _| requests.replace()),
            ("edit", |requests, _| requests.edit()),
            ("check the bound", |requests, _| {
                requests.admits();
            }),
        ];
        for (from, to) in [
            (
                "copying",
                [
                    "copying", "copying", "copying", "ended", "copying", "copying",
                ],
            ),
            ("held", ["sent", "ended", "held", "ended", "ended", "held"]),
            ("sent", ["sent", "sent", "ended", "ended", "ended", "sent"]),
        ] {
            for ((event, apply), to) in events.into_iter().zip(to) {
                let (_events, host) = ReaderEvents::pair();
                let mut requests = Requests::default();
                match from {
                    "copying" => requests.copy(1),
                    _ => requests.follow(follow(1, "note")),
                }
                if from == "sent" {
                    requests.send(Some(host.clone()));
                }
                assert_eq!(stage(&requests), from);
                apply(&mut requests, &host);
                assert_eq!(stage(&requests), to, "{event} from {from}");
            }
        }
    }

    #[test]
    fn a_link_ends_with_the_host_that_has_it() {
        let (events, host) = ReaderEvents::pair();
        let mut requests = Requests::default();
        requests.follow(follow(1, "note"));
        assert_eq!(requests.send(Some(host)).len(), 1);
        assert_eq!(requests.progress(), Some("Following"));
        drop(events);
        assert_eq!(requests.progress(), None);
        assert_eq!(requests.complete(1), None);

        let (_events, host) = ReaderEvents::pair();
        requests.follow(follow(2, "note"));
        requests.send(Some(host));
        assert_eq!(requests.complete(2).as_deref(), Some("note"));
        assert_eq!(requests.complete(2), None, "a reply ends a link once");
    }

    #[test]
    fn the_bound_counts_what_goes_on() {
        let (events, host) = ReaderEvents::pair();
        let mut requests = Requests::default();
        for id in 0..ACTION_LIMIT as u64 {
            assert!(requests.admits(), "action {id}");
            if id == 0 {
                requests.copy(id);
            } else {
                requests.follow(follow(id, "note"));
            }
        }
        assert!(!requests.admits());
        assert!(requests.release(0));
        assert!(requests.admits(), "a copy that ended frees its slot");
        requests.copy(100);
        assert_eq!(requests.send(Some(host)).len(), ACTION_LIMIT - 1);
        assert!(!requests.admits());
        drop(events);
        assert!(requests.admits(), "the links ended with their host");
        assert_eq!(requests.pending.len(), 1);
    }
}
