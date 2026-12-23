use std::{
    fmt::{self, Debug},
    hash::{Hash, Hasher},
    marker::PhantomData,
    ops::{Index, IndexMut},
    rc::Rc,
};

use slotmap::{SlotMap, new_key_type};

use crate::core::error::{Error, Result};

new_key_type! {
    /// Arena key kept private so slotmap's sentinel-key API cannot leak.
    struct RawNodeId;
}

/// Opaque identifier for a node in an application tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeId(RawNodeId);

/// A widget node and the incarnation it held when the stamp was taken.
///
/// A node keeps its ID when its widget is replaced, so work that belongs to
/// one widget checks the stamp: a stamp of a node that is gone, or that holds
/// another widget now, has expired.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WidgetStamp {
    /// The node.
    node: NodeId,
    /// The widget incarnation of the node.
    incarnation: u64,
}

impl WidgetStamp {
    /// Stamp `node` with its current incarnation.
    pub(crate) const fn new(node: NodeId, incarnation: u64) -> Self {
        Self { node, incarnation }
    }

    /// Return the node.
    #[must_use]
    pub const fn node(self) -> NodeId {
        self.node
    }

    /// Return the widget incarnation.
    pub(crate) const fn incarnation(self) -> u64 {
        self.incarnation
    }
}

/// Internal arena that translates between opaque node IDs and slotmap keys.
///
/// A clone is a cheap checkpoint. It shares the values with the original, and
/// mutable access to a shared value copies that one value first, so no change
/// to one arena shows in the other.
#[derive(Clone)]
pub struct NodeArena<T>(SlotMap<RawNodeId, Rc<T>>);

impl<T: Clone> NodeArena<T> {
    /// Construct an empty node arena.
    pub fn new() -> Self {
        Self(SlotMap::with_key())
    }

    /// Insert a value and return its opaque node identifier.
    pub fn insert(&mut self, value: T) -> NodeId {
        NodeId(self.0.insert(Rc::new(value)))
    }

    /// Return whether the arena contains an identifier.
    pub fn contains_key(&self, id: NodeId) -> bool {
        self.0.contains_key(id.0)
    }

    /// Borrow the value for an identifier.
    pub fn get(&self, id: NodeId) -> Option<&T> {
        self.0.get(id.0).map(Rc::as_ref)
    }

    /// Mutably borrow the value for an identifier, copied first if a clone
    /// of the arena shares it.
    pub fn get_mut(&mut self, id: NodeId) -> Option<&mut T> {
        self.0.get_mut(id.0).map(Rc::make_mut)
    }

    /// Borrow the value for an identifier, or fail with `Error::NodeNotFound`.
    pub fn require(&self, id: NodeId) -> Result<&T> {
        self.get(id).ok_or(Error::NodeNotFound(id))
    }

    /// Mutably borrow the value for an identifier, or fail with
    /// `Error::NodeNotFound`.
    pub fn require_mut(&mut self, id: NodeId) -> Result<&mut T> {
        self.get_mut(id).ok_or(Error::NodeNotFound(id))
    }

    /// Remove the value for an identifier, if there is one.
    pub fn remove(&mut self, id: NodeId) {
        self.0.remove(id.0);
    }

    /// Return the number of stored nodes.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Iterate over identifiers and borrowed values.
    pub fn iter(&self) -> impl Iterator<Item = (NodeId, &T)> + '_ {
        self.0.iter().map(|(id, value)| (NodeId(id), &**value))
    }

    /// Iterate over borrowed values in testing builds.
    #[cfg(any(test, feature = "testing"))]
    pub fn values(&self) -> impl Iterator<Item = &T> + '_ {
        self.0.values().map(Rc::as_ref)
    }
}

impl<T> Index<NodeId> for NodeArena<T> {
    type Output = T;

    fn index(&self, id: NodeId) -> &Self::Output {
        &self.0[id.0]
    }
}

impl<T: Clone> IndexMut<NodeId> for NodeArena<T> {
    fn index_mut(&mut self, id: NodeId) -> &mut Self::Output {
        Rc::make_mut(&mut self.0[id.0])
    }
}

#[cfg(test)]
/// Construct an opaque identifier for tests that do not own a live core.
pub fn testing_node_id() -> NodeId {
    let mut arena = NodeArena::new();
    arena.insert(())
}

/// Type-safe wrapper around a node identifier tied to a widget type.
pub struct TypedId<T> {
    /// Untyped node identifier.
    id: NodeId,
    /// Marker for the widget type.
    _marker: PhantomData<fn() -> T>,
}

impl<T> TypedId<T> {
    /// Wrap an identifier that has already been checked against the node arena.
    pub(crate) fn new(id: NodeId) -> Self {
        Self {
            id,
            _marker: PhantomData,
        }
    }
}

impl<T> Clone for TypedId<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for TypedId<T> {}

impl<T> Debug for TypedId<T> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("TypedId").field(&self.id).finish()
    }
}

impl<T> PartialEq for TypedId<T> {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl<T> Eq for TypedId<T> {}

impl<T> Hash for TypedId<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl<T> From<TypedId<T>> for NodeId {
    fn from(value: TypedId<T>) -> Self {
        value.id
    }
}

#[cfg(test)]
mod tests {
    use std::ptr;

    use super::*;

    #[test]
    fn a_change_to_an_arena_copies_only_that_value_from_its_clone() {
        let mut arena = NodeArena::new();
        let changed = arena.insert(1);
        let removed = arena.insert(2);
        let kept = arena.insert(3);
        let checkpoint = arena.clone();
        arena[changed] = 10;
        arena.remove(removed);
        let added = arena.insert(4);
        assert_eq!((arena[changed], checkpoint[changed]), (10, 1));
        assert_eq!(
            (arena.get(removed), checkpoint.get(removed)),
            (None, Some(&2))
        );
        assert!(!checkpoint.contains_key(added));
        assert!(ptr::eq(&arena[kept], &checkpoint[kept]), "shared");
    }
}
