//! The hosts of a reader, and the events that wait for them.

use std::rc::Weak;

use canopy::{error::Result, runtime::NodeWakeHandle};

use crate::host::{EventKind, Queue, ReaderEvent, ReaderEvents};

/// Jumps that wait for their host at most, before the oldest goes.
const JUMP_LIMIT: usize = 32;

/// One host: the kinds of event that it takes, and how to reach it.
#[derive(Debug)]
struct Host {
    /// The kinds that it takes. A host that lost them all takes only what
    /// waits, and does not wake.
    kinds: Vec<EventKind>,
    /// Its queue, which lives for as long as it keeps its [`ReaderEvents`].
    queue: Weak<Queue>,
    /// Its wake, which does nothing once its node is gone.
    wake: NodeWakeHandle,
}

/// The hosts of a reader. Each kind of event goes to the host that took it
/// last.
#[derive(Debug, Default)]
pub(super) struct Hosts {
    /// The hosts, in the order in which they came. One that dropped its
    /// [`ReaderEvents`] counts for nothing, and goes when the next comes.
    hosts: Vec<Host>,
}

impl Hosts {
    /// Send events of `kinds` to a new host, which `wake` wakes, in place of
    /// the hosts that took them before. What waits for those stays theirs.
    pub(super) fn serve(&mut self, kinds: &[EventKind], wake: NodeWakeHandle) -> ReaderEvents {
        debug_assert!(!kinds.is_empty(), "a host takes a kind of event");
        self.hosts.retain(|host| host.queue.strong_count() > 0);
        for host in &mut self.hosts {
            host.kinds.retain(|kind| !kinds.contains(kind));
        }
        let (events, queue) = ReaderEvents::pair();
        self.hosts.push(Host {
            kinds: kinds.to_vec(),
            queue,
            wake,
        });
        events
    }

    /// The host that takes events of `kind`.
    fn host(&self, kind: EventKind) -> Option<&Host> {
        self.hosts
            .iter()
            .find(|host| host.kinds.contains(&kind) && host.queue.strong_count() > 0)
    }

    /// Whether a host takes events of `kind`.
    pub(super) fn serves(&self, kind: EventKind) -> bool {
        self.host(kind).is_some()
    }

    /// The queue of the host that takes events of `kind`.
    pub(super) fn queue(&self, kind: EventKind) -> Option<Weak<Queue>> {
        self.host(kind).map(|host| host.queue.clone())
    }

    /// Queue `event` for the host that takes its kind, and wake that host.
    /// Without one, the event goes.
    pub(super) fn push(&self, event: ReaderEvent) -> Result<()> {
        let kind = event.kind();
        let Some(host) = self.host(kind) else {
            return Ok(());
        };
        if let Some(queue) = host.queue.upgrade() {
            let mut queue = queue.borrow_mut();
            if kind == EventKind::Jump {
                let jumps = |event: &ReaderEvent| event.kind() == EventKind::Jump;
                if queue.iter().filter(|event| jumps(event)).count() >= JUMP_LIMIT
                    && let Some(oldest) = queue.iter().position(jumps)
                {
                    queue.remove(oldest);
                }
            }
            queue.push_back(event);
        }
        host.wake.wake()?;
        Ok(())
    }

    /// Wake each host that takes a kind of event, for a publication.
    pub(super) fn wake(&self) -> Result<()> {
        for host in &self.hosts {
            if !host.kinds.is_empty() && host.queue.strong_count() > 0 {
                host.wake.wake()?;
            }
        }
        Ok(())
    }

    /// Remove the events that belong to a replaced document. The edits stay,
    /// because each addresses a text that its host still holds.
    pub(super) fn clear_document(&self) {
        self.keep(|kind| kind == EventKind::Edit);
    }

    /// Remove the events that address bytes of the text before an edit. The
    /// document stays, and so do its resources.
    pub(super) fn clear_edit(&self) {
        self.keep(|kind| matches!(kind, EventKind::Edit | EventKind::Resource));
    }

    /// Keep only the waiting events of the kinds that `keep` names.
    fn keep(&self, keep: impl Fn(EventKind) -> bool) {
        for queue in self.hosts.iter().filter_map(|host| host.queue.upgrade()) {
            queue.borrow_mut().retain(|event| keep(event.kind()));
        }
    }

    /// How many edits wait for a host.
    pub(super) fn edits(&self) -> usize {
        self.hosts
            .iter()
            .filter_map(|host| host.queue.upgrade())
            .map(|queue| {
                let edit = |event: &&ReaderEvent| event.kind() == EventKind::Edit;
                queue.borrow().iter().filter(edit).count()
            })
            .sum()
    }
}
