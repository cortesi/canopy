//! Driver-owned deadlines for widget poll callbacks.

use std::{
    cmp::Ordering,
    collections::{HashMap, binary_heap::BinaryHeap},
    fmt::Debug,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use crate::{
    NodeId,
    core::{id::WidgetStamp, wake::PollOwner},
    error::{Error, Result},
};

/// Minimum timer delay. Explicit node wakes can still poll immediately.
const MIN_POLL_INTERVAL: Duration = Duration::from_millis(1);

/// Delay of a poll whose requested delay overflows the clock: about thirty
/// years, as Tokio's far future.
const FAR_POLL_DELAY: Duration = Duration::from_secs(86_400 * 365 * 30);

/// Monotonic time source shared by driver scheduling and deterministic tests.
pub trait Clock: Debug + Send + Sync {
    /// Return the current monotonic time.
    fn now(&self) -> Instant;

    /// Move the clock forward by `duration`, so deadlines within it fall due
    /// at once.
    fn advance(&self, duration: Duration) -> Result<()>;
}

/// Production monotonic clock: system time plus the time that scripts
/// advanced it by, which stays zero unless a script calls `canopy.advance`.
#[derive(Debug, Default)]
pub struct SystemClock {
    /// Total time that scripts advanced the clock by.
    offset: Mutex<Duration>,
}

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        let offset = *self.offset.lock().unwrap_or_else(PoisonError::into_inner);
        Instant::now() + offset
    }

    fn advance(&self, duration: Duration) -> Result<()> {
        let mut offset = self.offset.lock().unwrap_or_else(PoisonError::into_inner);
        // `now` adds the offset to the system time, so the sum must be in the
        // platform's instant range too.
        *offset = offset
            .checked_add(duration)
            .filter(|offset| Instant::now().checked_add(*offset).is_some())
            .ok_or_else(|| Error::Invalid("clock offset overflow".into()))?;
        Ok(())
    }
}

/// One scheduled incarnation of a node callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PendingNode {
    /// Monotonic instant when this callback becomes due.
    deadline: Instant,
    /// Widget incarnation and optional attachment that own this callback.
    stamp: PollOwner,
}

impl PartialOrd for PendingNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PendingNode {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .deadline
            .cmp(&self.deadline)
            .then_with(|| other.stamp.cmp(&self.stamp))
    }
}

/// Deadline heap with one authoritative entry per node and bounded stale
/// entries.
#[derive(Default, Debug)]
struct PendingHeap {
    /// Deadline-ordered entries, including bounded stale entries.
    nodes: BinaryHeap<PendingNode>,
    /// Latest accepted deadline for each node.
    deadlines: HashMap<NodeId, PendingNode>,
}

impl PendingHeap {
    /// Replace one node deadline and bound obsolete heap entries.
    fn schedule(&mut self, stamp: PollOwner, deadline: Instant) {
        let pending = PendingNode { deadline, stamp };
        self.deadlines.insert(stamp.node(), pending);
        self.nodes.push(pending);
        self.compact();
    }

    /// Rebuild when stale entries outnumber current deadlines.
    fn compact(&mut self) {
        if self.nodes.len() > self.deadlines.len().saturating_mul(2) {
            self.nodes = self.deadlines.values().copied().collect();
        }
    }

    /// Remove obsolete entries before inspecting the next callback.
    fn discard_stale(&mut self) {
        while self
            .nodes
            .peek()
            .is_some_and(|pending| self.deadlines.get(&pending.stamp.node()) != Some(pending))
        {
            self.nodes.pop();
        }
    }

    /// Return the earliest authoritative deadline.
    fn next_deadline(&mut self) -> Option<Instant> {
        self.discard_stale();
        self.nodes.peek().map(|pending| pending.deadline)
    }

    /// Remove and return every callback due at the supplied instant.
    fn collect(&mut self, now: Instant) -> Vec<PollOwner> {
        let mut due = Vec::new();
        loop {
            self.discard_stale();
            let Some(pending) = self.nodes.peek() else {
                break;
            };
            if pending.deadline > now {
                break;
            }
            let pending = self.nodes.pop().expect("pending deadline exists");
            if self.deadlines.remove(&pending.stamp.node()) == Some(pending) {
                due.push(pending.stamp);
            }
        }
        self.compact();
        due
    }
}

/// Poll deadlines serviced by the application driver without a worker thread.
#[derive(Debug)]
pub struct Poller {
    /// Scheduled callbacks owned by this application.
    pending: PendingHeap,
    /// The delay each widget's last successful poll requested, which a failed
    /// poll repeats.
    intervals: HashMap<NodeId, (PollOwner, Duration)>,
    /// Time source shared with driver deadline calculations.
    clock: Arc<dyn Clock>,
}

impl Poller {
    /// Construct a scheduler using an explicit monotonic clock.
    pub(crate) fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self {
            pending: PendingHeap::default(),
            intervals: HashMap::new(),
            clock,
        }
    }

    /// Install a testing clock before any pending deadline exists.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn set_clock(&mut self, clock: Arc<dyn Clock>) -> Result<()> {
        if !self.pending.deadlines.is_empty() {
            return Err(Error::Invalid(
                "cannot replace a clock with pending poll deadlines".into(),
            ));
        }
        self.clock = clock;
        Ok(())
    }

    /// Return the scheduler's current time.
    pub(crate) fn now(&self) -> Instant {
        self.clock.now()
    }

    /// Replace the pending callback, allowing the adapter to sleep between
    /// polls.
    ///
    /// A delay past the clock's range saturates to a far deadline, which
    /// never falls due in practice.
    pub(crate) fn schedule(&mut self, stamp: PollOwner, duration: Duration) {
        let now = self.now();
        let Some(deadline) = now
            .checked_add(duration.max(MIN_POLL_INTERVAL))
            .or_else(|| now.checked_add(FAR_POLL_DELAY))
        else {
            return;
        };
        self.pending.schedule(stamp, deadline);
    }

    /// Remember the delay a successful poll requested, or forget it when the
    /// poll stopped scheduled polling.
    pub(crate) fn set_interval(&mut self, stamp: PollOwner, interval: Option<Duration>) {
        match interval {
            Some(interval) => {
                self.intervals.insert(stamp.node(), (stamp, interval));
            }
            None => {
                self.intervals.remove(&stamp.node());
            }
        }
    }

    /// Return the delay the last successful poll of this widget incarnation
    /// requested.
    pub(crate) fn interval(&self, stamp: PollOwner) -> Option<Duration> {
        self.intervals
            .get(&stamp.node())
            .filter(|(owner, _)| owner.widget == stamp.widget)
            .map(|(_, interval)| *interval)
    }

    /// Cancel work belonging to the specified widget incarnation.
    pub(crate) fn cancel_owner(&mut self, widget: WidgetStamp) {
        if self
            .pending
            .deadlines
            .get(&widget.node())
            .is_some_and(|pending| pending.stamp.widget == widget)
        {
            self.pending.deadlines.remove(&widget.node());
            self.pending.compact();
        }
    }

    /// Cancel work whose lifetime is no longer valid after a structural commit.
    pub(crate) fn retain(&mut self, mut valid: impl FnMut(PollOwner) -> bool) {
        self.pending
            .deadlines
            .retain(|_, pending| valid(pending.stamp));
        self.pending.compact();
        self.intervals.retain(|_, (stamp, _)| valid(*stamp));
    }

    /// Return the earliest pending deadline for adapter waiting.
    pub(crate) fn next_deadline(&mut self) -> Option<Instant> {
        self.pending.next_deadline()
    }

    /// Remove callbacks due under the injected clock.
    pub(crate) fn collect_due(&mut self) -> Vec<PollOwner> {
        let now = self.now();
        self.pending.collect(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{core::id::testing_node_id, testing::ManualClock};

    fn stamp() -> PollOwner {
        PollOwner {
            widget: WidgetStamp::new(testing_node_id(), 1),
            attachment: None,
        }
    }

    #[test]
    fn rescheduling_and_cancellation_use_latest_incarnation() -> Result<()> {
        let clock = Arc::new(ManualClock::new());
        let mut poller = Poller::with_clock(clock.clone());
        let old = stamp();
        poller.schedule(old, Duration::from_secs(10));
        let current = PollOwner {
            widget: WidgetStamp::new(old.node(), 2),
            ..old
        };
        poller.schedule(current, Duration::from_secs(20));
        poller.cancel_owner(old.widget);
        clock.advance(Duration::from_secs(15))?;
        assert!(poller.collect_due().is_empty());
        clock.advance(Duration::from_secs(5))?;
        assert_eq!(poller.collect_due(), [current]);
        assert_eq!(poller.next_deadline(), None);
        Ok(())
    }

    #[test]
    fn repeated_rescheduling_bounds_heap_storage() -> Result<()> {
        let mut poller = Poller::with_clock(Arc::new(SystemClock::default()));
        let owner = stamp();
        for delay in 0..10_000 {
            poller.schedule(owner, Duration::from_secs(delay));
            assert!(poller.pending.nodes.len() <= 2);
        }
        poller.cancel_owner(owner.widget);
        assert!(poller.pending.nodes.is_empty());
        assert_eq!(poller.next_deadline(), None);
        Ok(())
    }

    #[test]
    fn lifetime_cancellation_discards_due_work() -> Result<()> {
        let clock = Arc::new(ManualClock::new());
        let mut poller = Poller::with_clock(clock.clone());
        let owner = PollOwner {
            attachment: Some(4),
            ..stamp()
        };
        poller.schedule(owner, Duration::ZERO);
        clock.advance(MIN_POLL_INTERVAL)?;
        poller.retain(|stamp| stamp.attachment.is_none());
        assert!(poller.collect_due().is_empty());
        assert_eq!(poller.next_deadline(), None);
        Ok(())
    }

    #[test]
    fn a_system_clock_refuses_an_advance_past_its_range() -> Result<()> {
        let clock = SystemClock::default();
        for duration in [Duration::MAX, Duration::from_secs(u64::MAX)] {
            assert!(clock.advance(duration).is_err());
        }

        // The refused advances left the clock as it was.
        let before = clock.now();
        clock.advance(Duration::from_secs(60))?;
        let moved = clock.now().duration_since(before);
        assert!(moved >= Duration::from_secs(60) && moved < Duration::from_secs(120));
        Ok(())
    }

    #[test]
    fn an_overflowing_delay_saturates_to_a_deadline_that_never_falls_due() -> Result<()> {
        let clock = Arc::new(ManualClock::new());
        let mut poller = Poller::with_clock(clock.clone());
        let owner = stamp();
        poller.schedule(owner, Duration::MAX);
        let deadline = poller.next_deadline().expect("the owner keeps a deadline");
        assert!(deadline >= clock.now() + Duration::from_secs(86_400 * 365));
        clock.advance(Duration::from_secs(86_400))?;
        assert!(poller.collect_due().is_empty());
        Ok(())
    }
}
