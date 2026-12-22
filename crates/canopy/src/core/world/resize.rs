//! Observation of node sizes: which nodes a layout resized, and whom to poll.

use std::mem;

use super::Core;
use crate::{
    Invalidation, NodeId,
    error::Result,
    geom::Size,
    runtime::{NodeWakeHandle, PollLifetime},
};

/// A widget that polls when the size of a node changes. The node holds it, so
/// the observation ends with the node, and a rollback restores it.
#[derive(Clone, Debug)]
pub struct LayoutObserver {
    /// Polls the widget, until the widget goes.
    wake: NodeWakeHandle,
    /// Sizes of the outer rectangle and of the content that the widget last
    /// heard of, or `None` before the first layout of the observation.
    seen: Option<(Size, Size)>,
}

impl Core {
    /// Poll `observer` after each layout that changes the size of `observed`,
    /// and after the next layout whatever the size is.
    ///
    /// The observation also ends when the observer's widget is removed or
    /// replaced, because its wake handle then expires. A repeated registration
    /// has no effect.
    pub(crate) fn observe_layout(&mut self, observer: NodeId, observed: NodeId) -> Result<()> {
        self.nodes.require(observed)?;
        let wake = self.wake_handle(observer, PollLifetime::Node)?;
        let observers = &mut self.nodes.require_mut(observed)?.layout_observers;
        if observers
            .iter()
            .any(|known| known.wake.owner() == wake.owner())
        {
            return Ok(());
        }
        observers.push(LayoutObserver { wake, seen: None });
        self.invalidate(Invalidation::Layout);
        Ok(())
    }

    /// Return the wake of each observer of a node that the layouts since the
    /// last call resized, and note the new sizes.
    ///
    /// A hidden node has an empty size. A detached node has no layout, so its
    /// observers wait until it is attached.
    pub(crate) fn take_resized(&mut self) -> Vec<NodeWakeHandle> {
        if !mem::take(&mut self.layout_unobserved) {
            return Vec::new();
        }
        let observed = self
            .nodes
            .iter()
            .filter(|(_, node)| !node.layout_observers.is_empty())
            .map(|(node_id, _)| node_id)
            .collect::<Vec<_>>();
        let mut resized = Vec::new();
        for node_id in observed {
            let attached = self.is_attached_to_root(node_id);
            let node = &mut self.nodes[node_id];
            node.layout_observers
                .retain(|observer| !observer.wake.is_expired());
            if !attached {
                continue;
            }
            let sizes = Some((node.view.outer.size(), node.view.content.size()));
            for observer in &mut node.layout_observers {
                if observer.seen != sizes {
                    observer.seen = sizes;
                    resized.push(observer.wake.clone());
                }
            }
        }
        resized
    }
}
