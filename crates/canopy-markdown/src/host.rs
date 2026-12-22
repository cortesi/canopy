//! What the reader asks its host for: to follow a local link, and to supply
//! the resources of the document. The reader copies and opens URLs itself.

use std::{collections::BTreeMap, mem, sync::Arc};

use canopy_widgets::image::RgbaImage;

use crate::document::LocalLink;

/// An effect the embedding application may perform once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostAction {
    /// Follow a link to a document of the host's own, which the host finds.
    OpenLocal(LocalLink),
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

/// A resource the document needs from the host. Unlike a [`HostAction`], a
/// reader may need a resource again, so resources travel on their own
/// requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceRequest {
    /// Identifier the reply names; never reused.
    pub id: u64,
    /// The document epoch that needs it.
    pub epoch: u64,
    /// The document of the host's own that holds it.
    pub target: LocalLink,
    /// The link destination as the document writes it. A host names it to
    /// [`Markdown::recheck_destinations`](crate::Markdown::recheck_destinations).
    pub destination: String,
    /// What the reader asks for.
    pub kind: ResourceKind,
}

/// The host's answer to a resource request.
#[derive(Clone, Debug)]
pub enum Resource {
    /// The image, which the host bounds in size.
    Image(Arc<RgbaImage>),
    /// The note's text, which the host bounds in size.
    Text(String),
    /// What a link check names exists.
    Found,
    /// Nothing the request names exists.
    Missing,
    /// The host could not supply it, and why.
    Failed(String),
}

/// A unique host action, frozen at the displayed revision of its activation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRequest {
    /// Monotonic identifier, not reused on document replacement.
    pub id: u64,
    /// The document epoch at activation.
    pub epoch: u64,
    /// The displayed source revision at activation.
    pub revision: u64,
    /// Selected object identity, if this came from an object.
    pub object: Option<u64>,
    /// One complete immutable effect.
    pub action: HostAction,
}

/// The result of one host request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostOutcome {
    /// The host performed the action.
    Success,
    /// Host policy declined the action.
    Rejected(String),
    /// The host attempted the action but it failed.
    Failed(String),
}

/// A reply to a request that the host has already drained.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostReply {
    /// Request being acknowledged.
    pub id: u64,
    /// Success, rejection, or failure.
    pub outcome: HostOutcome,
}

/// Where and when the user activated a copy or a local link.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ActionContext {
    /// Request identity.
    pub id: u64,
    /// Epoch at activation.
    pub epoch: u64,
    /// Revision at activation.
    pub revision: u64,
    /// Object at activation.
    pub object: Option<u64>,
}

/// Where an action stands.
#[derive(Debug)]
enum Stage {
    /// The slot of a copy, whose text a worker prepares, or of a request
    /// before its action is known.
    Reserved,
    /// Ready for the host.
    Ready(HostRequest),
    /// Drained by the host, and awaiting its reply.
    Delivered,
}

/// The copies that the reader prepares and the requests that its host serves,
/// under one bound. The host takes each request once, and answers it once.
#[derive(Default)]
pub(crate) struct Requests {
    /// Last allocated identity.
    next: u64,
    /// Each action that has not ended, in activation order, with where it
    /// stands.
    pending: BTreeMap<u64, (ActionContext, Stage)>,
}

impl Requests {
    /// Reserve a slot for an action, unless `limit` actions hold one.
    pub fn reserve(
        &mut self,
        epoch: u64,
        revision: u64,
        object: Option<u64>,
        limit: usize,
    ) -> Option<ActionContext> {
        if self.pending.len() >= limit {
            return None;
        }
        self.next = self.next.checked_add(1)?;
        let context = ActionContext {
            id: self.next,
            epoch,
            revision,
            object,
        };
        self.pending.insert(context.id, (context, Stage::Reserved));
        Some(context)
    }

    /// Make the action of a reserved slot ready for the host. Returns false
    /// for a slot that was released or replaced, or that has its action.
    pub fn publish(&mut self, id: u64, action: HostAction) -> bool {
        let Some((context, stage @ Stage::Reserved)) = self.pending.get_mut(&id) else {
            return false;
        };
        *stage = Stage::Ready(HostRequest {
            id,
            epoch: context.epoch,
            revision: context.revision,
            object: context.object,
            action,
        });
        true
    }

    /// Free the slot of a copy that ended. Returns false if a replacement of
    /// the document canceled the copy before, so it must not take effect.
    pub fn release(&mut self, id: u64) -> bool {
        self.pending.remove(&id).is_some()
    }

    /// What the latest action that has not ended does, or `None` when every
    /// action ended.
    pub fn progress(&self) -> Option<&'static str> {
        let (_, (_, stage)) = self.pending.last_key_value()?;
        Some(match stage {
            Stage::Reserved => "Copying",
            Stage::Ready(_) | Stage::Delivered => "Following",
        })
    }

    /// Whether [`Self::take`] has a request for the host.
    pub fn ready(&self) -> bool {
        self.pending
            .values()
            .find(|(_, stage)| !matches!(stage, Stage::Delivered))
            .is_some_and(|(_, stage)| matches!(stage, Stage::Ready(_)))
    }

    /// Give each request to the host once, in activation order. A reserved
    /// slot holds back the requests after it: a host replaces the document to
    /// follow a link, which would cancel the copy that the user made before.
    pub fn take(&mut self, limit: usize) -> Vec<HostRequest> {
        let mut output = Vec::new();
        for (_, stage) in self
            .pending
            .values_mut()
            .filter(|(_, stage)| !matches!(stage, Stage::Delivered))
            .take(limit)
        {
            match mem::replace(stage, Stage::Delivered) {
                Stage::Ready(request) => output.push(request),
                held => {
                    *stage = held;
                    break;
                }
            }
        }
        output
    }

    /// Match one reply; duplicate and canceled replies are ignored.
    pub fn complete(&mut self, id: u64) -> Option<ActionContext> {
        if !matches!(self.pending.get(&id), Some((_, Stage::Delivered))) {
            return None;
        }
        self.pending.remove(&id).map(|(context, _)| context)
    }

    /// Cancel every action at document replacement, preserving the
    /// identifier sequence.
    pub fn replace(&mut self) {
        self.pending.clear();
    }

    /// Cancel the requests to the host at an edit of the text. A copy goes
    /// on, because it holds the text that the user copied.
    pub fn edit(&mut self) {
        self.pending
            .retain(|_, (_, stage)| matches!(stage, Stage::Reserved));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A request to follow a link to `path`.
    fn follow(path: &str) -> HostAction {
        HostAction::OpenLocal(LocalLink {
            path: path.into(),
            fragment: None,
            wiki: false,
        })
    }

    #[test]
    fn a_copy_holds_back_the_requests_after_it() {
        let mut requests = Requests::default();
        let before = requests.reserve(1, 1, None, 4).unwrap();
        let copy = requests.reserve(1, 1, None, 4).unwrap();
        let after = requests.reserve(1, 1, None, 4).unwrap();
        assert!(requests.publish(before.id, follow("before")));
        assert!(requests.publish(after.id, follow("after")));
        let taken = |requests: &mut Requests| {
            requests
                .take(4)
                .into_iter()
                .map(|request| request.action)
                .collect::<Vec<_>>()
        };
        assert!(requests.ready());
        assert_eq!(taken(&mut requests), [follow("before")]);
        assert!(!requests.ready(), "the copy goes on");
        assert!(taken(&mut requests).is_empty());
        assert!(requests.release(copy.id));
        assert!(requests.ready());
        assert_eq!(taken(&mut requests), [follow("after")]);
        assert!(!requests.ready(), "the host took every request");
        assert!(!requests.release(copy.id), "a copy ends once");
    }

    #[test]
    fn each_event_moves_each_stage() {
        // A reserved request publishes once, and is taken once, and its reply
        // completes it once.
        let mut requests = Requests::default();
        let id = requests.reserve(1, 1, None, 4).unwrap().id;
        assert!(
            requests.complete(id).is_none(),
            "a reserved request has no reply"
        );
        assert!(requests.publish(id, follow("note")));
        assert!(
            !requests.publish(id, follow("note")),
            "a ready request publishes once"
        );
        assert!(
            requests.complete(id).is_none(),
            "a ready request has no reply"
        );
        assert_eq!(requests.take(4).len(), 1);
        assert!(
            !requests.publish(id, follow("note")),
            "a delivered request publishes once"
        );
        assert!(
            requests.take(4).is_empty(),
            "a delivered request is taken once"
        );
        assert_eq!(requests.complete(id).map(|context| context.id), Some(id));
        assert!(requests.complete(id).is_none(), "a reply completes once");
        // A release in any stage forgets the request.
        for stage in 0..3 {
            let id = requests.reserve(1, 1, None, 4).unwrap().id;
            if stage > 0 {
                requests.publish(id, follow("note"));
            }
            if stage > 1 {
                requests.take(4);
            }
            assert!(requests.release(id), "stage {stage}");
            assert!(!requests.publish(id, follow("note")), "stage {stage}");
            assert!(requests.take(4).is_empty(), "stage {stage}");
            assert!(requests.complete(id).is_none(), "stage {stage}");
        }
    }

    #[test]
    fn queue_bounds_draining_and_late_replies() {
        let mut requests = Requests::default();
        let first = requests.reserve(1, 2, None, 1).unwrap();
        assert!(requests.reserve(1, 3, None, 1).is_none());
        assert!(requests.publish(first.id, follow("first")));
        assert_eq!(requests.take(1).len(), 1);
        assert!(requests.take(1).is_empty());
        assert!(requests.complete(first.id).is_some());
        assert!(requests.complete(first.id).is_none());
        let second = requests.reserve(1, 3, None, 1).unwrap();
        requests.replace();
        assert!(!requests.publish(second.id, follow("stale")));
        assert!(!requests.release(second.id));
        assert!(requests.complete(second.id).is_none());
        assert!(requests.reserve(2, 1, None, 1).unwrap().id > second.id);
    }

    #[test]
    fn an_edit_cancels_the_requests_and_keeps_the_copies() {
        let mut requests = Requests::default();
        let [delivered, ready, copy] =
            [1, 2, 3].map(|revision| requests.reserve(1, revision, None, 3).unwrap().id);
        requests.publish(delivered, follow("delivered"));
        assert_eq!(requests.take(3).len(), 1);
        requests.publish(ready, follow("ready"));
        requests.edit();
        assert!(requests.complete(delivered).is_none());
        assert!(requests.take(3).is_empty());
        assert!(requests.release(copy));
    }
}
