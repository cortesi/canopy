//! Node render integration tests.

#[cfg(test)]
mod tests {
    use canopy::{
        Context, NodeId, NodeName, ViewContext, Widget, buf,
        error::Result,
        geom::Size,
        layout::{Direction, LayoutOverride},
        render::Render,
        testing::harness::Harness,
    };

    struct NodeB;

    impl NodeB {
        fn new() -> Self {
            Self
        }
    }

    impl Widget for NodeB {
        fn render(&mut self, r: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
            r.fill("", ctx.view().outer_rect_local(), 'B')?;
            Ok(())
        }

        fn name(&self) -> NodeName {
            NodeName::convert("node_b")
        }
    }

    struct NodeA;

    impl NodeA {
        fn new() -> Self {
            Self
        }
    }

    impl Widget for NodeA {
        fn name(&self) -> NodeName {
            NodeName::convert("node_a")
        }
    }

    struct Root;

    impl Root {
        fn new() -> Self {
            Self
        }
    }

    impl Widget for Root {
        fn name(&self) -> NodeName {
            NodeName::convert("root")
        }
    }

    fn style_flex_child(core: &mut dyn Context, id: NodeId) -> Result<()> {
        core.set_layout_override(id, LayoutOverride::fill())
    }

    fn build_split_tree(core: &mut dyn Context, depth: usize, horizontal: bool) -> Result<NodeId> {
        let node: NodeId = core.create_detached(NodeA::new())?.into();
        let direction = if horizontal {
            Direction::Row
        } else {
            Direction::Column
        };
        core.set_layout_override(
            node,
            LayoutOverride::new()
                .direction(direction)
                .min_width(1)
                .min_height(1),
        )?;
        if depth == 0 {
            return Ok(node);
        }

        let left = build_split_tree(core, depth - 1, !horizontal)?;
        let right = build_split_tree(core, depth - 1, !horizontal)?;
        core.set_children(node, vec![left, right])?;
        style_flex_child(core, left)?;
        style_flex_child(core, right)?;
        Ok(node)
    }

    #[test]
    fn test_simple_node_fill() -> Result<()> {
        let mut h = Harness::builder(Root::new()).size(30, 10).build()?;

        h.canopy.with_root_context(|context| {
            let node_a: NodeId = context.create_detached(NodeA::new())?.into();
            let node_b: NodeId = context.create_detached(NodeB::new())?.into();
            context.set_children(h.root, vec![node_a])?;
            context.set_children(node_a, vec![node_b])?;
            context.set_layout_override(h.root, LayoutOverride::fill())?;
            context.set_layout_override(
                node_a,
                LayoutOverride::new().fixed_width(10).fixed_height(5),
            )?;
            context.set_layout_override(node_b, LayoutOverride::fill())
        })?;

        h.render()?;
        h.tbuf().assert_matches(buf![
            "BBBBBBBBBB                    "
            "BBBBBBBBBB                    "
            "BBBBBBBBBB                    "
            "BBBBBBBBBB                    "
            "BBBBBBBBBB                    "
            "                              "
            "                              "
            "                              "
            "                              "
            "                              "
        ]);
        Ok(())
    }

    #[test]
    fn test_zero_size_child_at_boundary_renders() -> Result<()> {
        let mut h = Harness::builder(Root::new()).size(10, 10).build()?;

        let bottom = h.canopy.with_root_context(|context| {
            let container: NodeId = context.create_detached(NodeA::new())?.into();
            let top: NodeId = context.create_detached(NodeB::new())?.into();
            let bottom: NodeId = context.create_detached(NodeA::new())?.into();
            context.set_children(h.root, vec![container])?;
            context.set_children(container, vec![top, bottom])?;
            context.set_layout_override(h.root, LayoutOverride::fill())?;
            context.set_layout_override(container, LayoutOverride::fill())?;
            context
                .set_layout_override(top, LayoutOverride::new().fixed_width(10).fixed_height(10))?;
            context.set_layout_override(
                bottom,
                LayoutOverride::new().fixed_width(10).fixed_height(0),
            )?;
            Ok(bottom)
        })?;

        h.render()?;

        let bottom_view = h
            .canopy
            .with_root_view(|context| context.view_of(bottom))
            .expect("node missing");
        assert!(bottom_view.outer.is_empty());
        assert_eq!(bottom_view.outer.tl.y, 10);

        Ok(())
    }

    #[test]
    fn test_resize_deep_tree_does_not_error() -> Result<()> {
        let mut h = Harness::builder(Root::new()).size(123, 31).build()?;

        h.canopy.with_root_context(|context| {
            let tree = build_split_tree(context, 5, true)?;
            context.set_children(h.root, vec![tree])?;
            context.set_layout_override(h.root, LayoutOverride::fill())?;
            style_flex_child(context, tree)
        })?;

        h.render()?;
        h.canopy.set_screen_size(Size::new(246, 63))?;
        h.render()?;
        h.canopy.set_screen_size(Size::new(123, 31))?;
        h.render()?;

        h.canopy.with_root_view(|context| {
            let mut stack = vec![h.root];
            while let Some(node_id) = stack.pop() {
                for child in context.children_of(node_id).into_iter().rev() {
                    stack.push(child);
                }
                let layout = context.layout_of(node_id).expect("node layout");
                let view = context.view_of(node_id).expect("node view");
                let path = context.path_of(h.root, node_id);
                if let Some(min_width) = layout.min_width
                    && min_width >= 1
                {
                    assert!(
                        view.outer.w >= 1,
                        "node {path} width unexpectedly below min size"
                    );
                }
                if let Some(min_height) = layout.min_height
                    && min_height >= 1
                {
                    assert!(
                        view.outer.h >= 1,
                        "node {path} height unexpectedly below min size"
                    );
                }
            }
        });

        Ok(())
    }
}
