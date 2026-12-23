//! Explicit identity scoped to an arena subtree.

use super::Core;
use crate::{
    Invalidation, NodeId,
    error::{Error, Result},
    tree::NodeIdentity,
};

impl Core {
    /// Assign an identity after validating its scope and uniqueness.
    pub(crate) fn set_identity(&mut self, node: NodeId, scope: NodeId, key: &str) -> Result<()> {
        self.nodes.require(node)?;
        self.nodes.require(scope)?;
        if !self.is_ancestor_or_self(scope, node) {
            return Err(Error::Invalid(
                "identity owner must belong to its scope subtree".into(),
            ));
        }
        let identity = NodeIdentity {
            scope,
            key: key.into(),
        };
        if self.nodes[node].identity.as_ref() == Some(&identity) {
            return Ok(());
        }
        if self
            .semantic_keys
            .get(&(scope, key.into()))
            .is_some_and(|other| *other != node && self.nodes.contains_key(*other))
        {
            return Err(Error::Invalid(format!(
                "duplicate identity {key:?} in the scope of {}",
                self.node_path_label(scope)
            )));
        }
        self.clear_identity(node)?;
        self.semantic_keys.insert((scope, key.into()), node);
        self.nodes[node].identity = Some(identity);
        self.invalidate(Invalidation::Semantics);
        Ok(())
    }

    /// Clear one node's registration without changing its structural child key.
    pub(crate) fn clear_identity(&mut self, node: NodeId) -> Result<()> {
        let entry = self.nodes.require_mut(node)?;
        if let Some(identity) = entry.identity.take() {
            self.semantic_keys.remove(&(identity.scope, identity.key));
            self.invalidate(Invalidation::Semantics);
        }
        Ok(())
    }

    /// Find a registered key within an explicit live arena scope.
    pub(crate) fn find_identity(&self, scope: NodeId, key: &str) -> Result<Option<NodeId>> {
        self.nodes.require(scope)?;
        Ok(self
            .semantic_keys
            .get(&(scope, key.into()))
            .copied()
            .filter(|node| self.nodes.contains_key(*node)))
    }

    /// Retire identities that no longer belong to their scope after an outer
    /// edit.
    pub(super) fn prune_semantic_keys(&mut self) {
        let retired: Vec<_> = self
            .nodes
            .iter()
            .filter_map(|(node, entry)| {
                entry
                    .identity
                    .as_ref()
                    .filter(|identity| {
                        !self.nodes.contains_key(identity.scope)
                            || !self.is_ancestor_or_self(identity.scope, node)
                    })
                    .map(|_| node)
            })
            .collect();
        for node in retired {
            self.nodes[node].identity = None;
        }
        self.semantic_keys.retain(|(scope, key), node| {
            self.nodes
                .get(*node)
                .and_then(|entry| entry.identity.as_ref())
                .is_some_and(|identity| identity.scope == *scope && identity.key == *key)
        });
    }

    /// Check the bidirectional identity index and settled scope membership.
    pub(super) fn validate_semantic_keys(&self) -> Result<()> {
        for (node, entry) in self.nodes.iter() {
            if let Some(identity) = &entry.identity {
                if self
                    .semantic_keys
                    .get(&(identity.scope, identity.key.clone()))
                    != Some(&node)
                {
                    return Err(Error::Internal(
                        "identity is missing from its scope index".into(),
                    ));
                }
                if self.tree_edit.is_none() && !self.is_ancestor_or_self(identity.scope, node) {
                    return Err(Error::Internal(
                        "identity lies outside its scope subtree".into(),
                    ));
                }
            }
        }
        for ((scope, key), node) in &self.semantic_keys {
            if !self
                .nodes
                .get(*node)
                .and_then(|entry| entry.identity.as_ref())
                .is_some_and(|identity| identity.scope == *scope && identity.key == *key)
            {
                return Err(Error::Internal(
                    "semantic scope index has no matching node identity".into(),
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{core::context::CoreContext, widget::Widget};

    struct Leaf;
    impl Widget for Leaf {}

    #[test]
    fn scoped_identity_tracks_moves_replacement_and_nested_rollback() -> Result<()> {
        let mut core = Core::new();
        let root = core.root;
        let a = core.create_detached(Leaf)?;
        let b = core.create_detached(Leaf)?;
        core.attach(root, a)?;
        core.attach(root, b)?;
        let child = core.create_detached(Leaf)?;
        core.attach(a, child)?;
        core.set_identity(child, a, "field")?;
        core.set_identity(b, b, "field")?;
        let duplicate = core.create_detached(Leaf)?;
        core.attach(a, duplicate)?;
        let error = core
            .set_identity(duplicate, a, "field")
            .expect_err("one node holds the key");
        assert_eq!(
            error.to_string(),
            "invalid: duplicate identity \"field\" in the scope of /root/leaf"
        );
        assert!(core.set_identity(child, b, "outside").is_err());
        core.with_tree_edit("wrap", |core| {
            let wrapper = core.create_detached(Leaf)?;
            core.detach(child)?;
            core.attach(wrapper, child)?;
            core.attach(a, wrapper)?;
            Ok(())
        })?;
        assert_eq!(core.find_identity(a, "field")?, Some(child));
        let failure: Result<()> = core.with_tree_edit("outer failure", |core| {
            core.detach(child)?;
            core.attach(b, child)?;
            let nested: Result<()> = core.with_tree_edit("inner failure", |core| {
                core.clear_identity(child)?;
                core.set_identity(child, b, "provisional")?;
                Err(Error::Invalid("rollback inner".into()))
            });
            assert!(nested.is_err());
            assert_eq!(core.find_identity(a, "field")?, Some(child));
            assert_eq!(core.find_identity(b, "provisional")?, None);
            Err(Error::Invalid("rollback outer".into()))
        });
        assert!(failure.is_err());
        assert_eq!(core.find_identity(a, "field")?, Some(child));
        core.with_tree_edit("move", |core| {
            core.detach(child)?;
            core.attach(b, child)
        })?;
        assert_eq!(core.find_identity(a, "field")?, None);
        core.set_identity(child, b, "child")?;
        core.replace_subtree(child, Leaf)?;
        assert_eq!(core.find_identity(b, "child")?, None);
        core.set_identity(child, b, "child")?;
        core.remove_subtree(child)?;
        assert_eq!(core.find_identity(b, "child")?, None);
        core.validate_semantic_keys()
    }

    #[test]
    fn detached_internal_scope_survives_attachment_and_clear_is_independent() -> Result<()> {
        let mut core = Core::new();
        let scope = core.create_detached(Leaf)?;
        let child = core.create_detached(Leaf)?;
        core.attach_slot(scope, "slot", child)?;
        let root = core.root;
        {
            let mut context = CoreContext::new(&mut core, scope);
            context.set_identity(child, scope, "field")?;
            assert_eq!(
                context.identity(child),
                Some(NodeIdentity {
                    scope,
                    key: "field".into()
                })
            );
            context.attach(root, scope)?;
            assert_eq!(context.find_identity(scope, "field")?, Some(child));
            context.clear_identity(child)?;
            assert_eq!(context.find_identity(scope, "field")?, None);
            assert_eq!(context.child_slot_of(scope, "slot"), Some(child));
        }
        core.validate_semantic_keys()
    }

    #[test]
    fn validate_semantic_keys_rejects_a_broken_index() -> Result<()> {
        let mut core = Core::new();
        let root = core.root;
        let scope = core.create_detached(Leaf)?;
        let other = core.create_detached(Leaf)?;
        core.attach(root, scope)?;
        core.attach(root, other)?;
        let child = core.create_detached(Leaf)?;
        core.attach(scope, child)?;
        core.set_identity(child, scope, "field")?;
        core.validate_semantic_keys()?;

        // The index loses the key of an identity.
        let key = (scope, "field".to_owned());
        core.semantic_keys.remove(&key);
        assert!(matches!(
            core.validate_semantic_keys(),
            Err(Error::Internal(_))
        ));
        core.semantic_keys.insert(key.clone(), child);

        // The index names a node without that identity.
        core.semantic_keys.insert((scope, "stale".into()), child);
        assert!(matches!(
            core.validate_semantic_keys(),
            Err(Error::Internal(_))
        ));
        core.semantic_keys.remove(&(scope, "stale".into()));

        // An identity lies outside its scope's subtree.
        core.semantic_keys.remove(&key);
        core.semantic_keys.insert((other, "field".into()), child);
        core.nodes[child].identity = Some(NodeIdentity {
            scope: other,
            key: "field".into(),
        });
        assert!(matches!(
            core.validate_semantic_keys(),
            Err(Error::Internal(_))
        ));
        Ok(())
    }
}
