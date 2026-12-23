//! What a parent says about a child: the name of its node and its style layer.

#[cfg(test)]
mod tests {
    use std::{any::type_name, cell::RefCell, rc::Rc};

    use canopy::{
        Child, Context, NodeId, TypedId, ViewContext, Widget, derive_commands,
        error::{Error, Result},
        layout::{Edges, Layout},
        path::Path,
        render::Render,
        style::Color,
        testing::harness::Harness,
        tree::ChildSlot,
    };

    canopy::slot!(LeafSlot: Leaf);

    /// Color of text under no layer.
    const PLAIN: Color = Color::Green;
    /// Color of text under the `panel` layer.
    const PANEL: Color = Color::Red;
    /// Color of text under the `own` layer of a leaf inside the `panel` layer.
    const OWN: Color = Color::Blue;

    /// The root of each scene, which places its children in a column.
    struct Stage;

    impl Widget for Stage {
        fn layout(&self) -> Layout {
            Layout::fill()
        }
    }

    /// A widget that writes its mark on its first row, and places its children
    /// below it.
    struct Leaf {
        /// The text it writes.
        mark: &'static str,
        /// The layer that it pushes itself.
        own: Option<&'static str>,
        /// The path that it mounts at, and then its mark for each poke.
        log: Rc<RefCell<Vec<String>>>,
    }

    #[derive_commands]
    impl Leaf {
        fn new(mark: &'static str) -> Self {
            Self {
                mark,
                own: None,
                log: Rc::default(),
            }
        }

        /// Note the mark.
        #[command]
        fn poke(&self) {
            self.log.borrow_mut().push(self.mark.to_string());
        }
    }

    impl Widget for Leaf {
        fn layout(&self) -> Layout {
            Layout::column()
                .flex_horizontal(1)
                .padding(Edges::new(1, 0, 0, 0))
        }

        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }

        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            let path = ctx.path_of(ctx.root_id(), ctx.node_id());
            self.log.borrow_mut().push(path.to_string());
            Ok(())
        }

        fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
            if let Some(own) = self.own {
                render.push_layer(own);
            }
            let row = ctx.view().outer_rect_local().line(0);
            render.text("text", row, self.mark)
        }
    }

    /// A way to add a child to the calling node.
    type Add = fn(&mut dyn Context, Child<Leaf>) -> Result<TypedId<Leaf>>;

    /// A change of a node's place or visibility.
    type Move = fn(&mut dyn Context, NodeId) -> Result<()>;

    /// Every way to add a child, each of which puts it under the root.
    const WAYS: [(&str, Add); 5] = [
        ("child", |ctx, leaf| ctx.add_child(ctx.node_id(), leaf)),
        ("slot", |ctx, leaf| {
            ctx.add_slot::<LeafSlot>(ctx.node_id(), leaf)
        }),
        ("detached", |ctx, leaf| {
            let node = ctx.create_detached(leaf)?;
            ctx.attach(ctx.node_id(), node)?;
            Ok(node)
        }),
        ("modal", |ctx, leaf| {
            let node = ctx.add_modal(leaf)?;
            ctx.set_hidden(node, false)?;
            Ok(node)
        }),
        ("wrapper", |ctx, leaf| {
            let inner = ctx.add_child(ctx.node_id(), Stage)?;
            let node = ctx.wrap_node(inner, leaf)?;
            ctx.attach(ctx.node_id(), node)?;
            Ok(node)
        }),
    ];

    /// Build an empty stage whose rules color text by the layers around it.
    fn stage() -> Result<Harness> {
        Harness::builder(Stage)
            .size(12, 6)
            .configure(|setup| {
                setup.widget_styles(|_, rules| {
                    rules
                        .fg("text", PLAIN)
                        .fg("panel/text", PANEL)
                        .fg("panel/own/text", OWN)
                        .apply();
                });
                setup.add_commands::<Leaf>()
            })
            .script(
                "bindings",
                r#"
                canopy.bind({ key = "x", path = "stage/side", description = "Poke", action = command.leaf.poke() })
                "#,
            )
            .build()
    }

    /// Render, and return the color of `mark`.
    fn color(harness: &mut Harness, mark: &str) -> Result<Color> {
        harness.render()?;
        let style = harness.tbuf().style_of(mark);
        Ok(style.expect("the mark shows").fg)
    }

    #[test]
    fn the_message_of_a_missing_child_says_what_is_missing() -> Result<()> {
        let mut harness = stage()?;
        let missing = harness.canopy.with_root_context(|ctx| {
            let slot = ctx.get_slot::<LeafSlot>(ctx.node_id()).err();
            let leaf = ctx.with_unique_descendant(|_: &mut Leaf, _| Ok(())).err();
            Ok([slot, leaf].map(|error| error.expect("no child is here").message()))
        })?;
        assert_eq!(
            missing,
            [
                format!("not found: a child in the slot `{}`", LeafSlot::KEY),
                format!("not found: a widget of the type `{}`", type_name::<Leaf>()),
            ]
        );
        Ok(())
    }

    #[test]
    fn a_node_takes_the_name_that_its_parent_gives() -> Result<()> {
        for (way, add) in WAYS {
            for (given, name) in [(Some("side"), "side"), (None, "leaf")] {
                let mut harness = stage()?;
                let leaf = Leaf::new("mark");
                let log = Rc::clone(&leaf.log);
                let child = match given {
                    Some(given) => leaf.named(given),
                    None => leaf.into(),
                };
                let node = harness.canopy.with_root_context(|ctx| {
                    let node = add(ctx, child)?;
                    ctx.set_focus(node)?;
                    Ok(node)
                })?;
                let path = Path::new(["stage", name]);
                assert_eq!(*log.borrow(), [path.to_string()], "{way} as it mounts");
                assert_eq!(
                    harness.find_nodes(&format!("stage/{name}"))?,
                    [NodeId::from(node)],
                    "{way}"
                );

                harness.render()?;
                harness.key('x')?;
                let poked = log.borrow().iter().any(|entry| entry == "mark");
                assert_eq!(poked, given.is_some(), "a path binding on a {way}");
            }
        }
        Ok(())
    }

    #[test]
    fn each_way_to_add_a_child_takes_a_layer() -> Result<()> {
        for (way, add) in WAYS {
            let mut harness = stage()?;
            harness
                .canopy
                .with_root_context(|ctx| add(ctx, Child::from(Leaf::new("plain"))))?;
            assert_eq!(color(&mut harness, "plain")?, PLAIN, "{way}");

            let mut harness = stage()?;
            harness.canopy.with_root_context(|ctx| {
                add(ctx, Leaf::new("mark").named("side").with_layer("panel"))
            })?;
            assert_eq!(color(&mut harness, "mark")?, PANEL, "{way}");
        }
        Ok(())
    }

    #[test]
    fn a_layer_lies_outside_the_layer_that_the_widget_pushes() -> Result<()> {
        let mut harness = stage()?;
        harness.canopy.with_root_context(|ctx| {
            let leaf = Leaf {
                own: Some("own"),
                ..Leaf::new("mark")
            };
            ctx.add_child(ctx.node_id(), Child::from(leaf).with_layer("panel"))
        })?;
        assert_eq!(color(&mut harness, "mark")?, OWN);
        Ok(())
    }

    #[test]
    fn a_layer_covers_the_descendants_and_no_sibling() -> Result<()> {
        let mut harness = stage()?;
        harness.canopy.with_root_context(|ctx| {
            let root = ctx.node_id();
            ctx.add_child(root, Leaf::new("before"))?;
            let panel = ctx.add_child(root, Child::from(Leaf::new("panel")).with_layer("panel"))?;
            let child = ctx.add_child(panel, Leaf::new("child"))?;
            ctx.add_child(child, Leaf::new("grandchild"))?;
            ctx.add_child(root, Leaf::new("after"))?;
            Ok(())
        })?;
        for (mark, expected) in [
            ("before", PLAIN),
            ("panel", PANEL),
            ("child", PANEL),
            ("grandchild", PANEL),
            ("after", PLAIN),
        ] {
            assert_eq!(color(&mut harness, mark)?, expected, "{mark}");
        }
        Ok(())
    }

    #[test]
    fn a_node_keeps_its_name_and_its_layer_as_it_moves() -> Result<()> {
        let mut harness = stage()?;
        let node = harness.canopy.with_root_context(|ctx| {
            let leaf = Leaf::new("mark").named("side").with_layer("panel");
            ctx.add_child(ctx.node_id(), leaf)
        })?;
        let moves: [(&str, &str, Move); 3] = [
            ("attached again", "stage/side", |ctx, node| {
                ctx.detach(node)?;
                ctx.attach(ctx.node_id(), node)
            }),
            ("shown again", "stage/side", |ctx, node| {
                ctx.set_hidden(node, true)?;
                ctx.set_hidden(node, false).map(|_| ())
            }),
            ("wrapped", "stage/box/side", |ctx, node| {
                let wrapper = ctx.wrap_node(node, Stage.named("box"))?;
                ctx.attach(ctx.node_id(), wrapper)
            }),
        ];
        for (moved, path, edit) in moves {
            harness
                .canopy
                .with_root_context(|ctx| edit(ctx, node.into()))?;
            assert_eq!(harness.find_nodes(path)?, [NodeId::from(node)], "{moved}");
            assert_eq!(color(&mut harness, "mark")?, PANEL, "{moved}");
        }
        Ok(())
    }

    #[test]
    fn a_failed_edit_removes_a_named_child_and_restores_an_older_one() -> Result<()> {
        let mut harness = stage()?;
        let (old, new) = harness.canopy.with_root_context(|ctx| {
            let root = ctx.node_id();
            let old = ctx.add_child(root, Leaf::new("old").named("side").with_layer("panel"))?;
            let mut new = None;
            let failed: Result<()> = ctx.edit_structure(|ctx| {
                new = Some(ctx.add_child(root, Leaf::new("new").named("next"))?);
                ctx.remove_subtree(old)?;
                Err(Error::app("rejected"))
            });
            assert!(failed.is_err());
            Ok((old, new.expect("the edit added a child")))
        })?;
        harness
            .canopy
            .with_root_view(|ctx| assert!(ctx.type_id_of(new).is_none()));
        assert_eq!(harness.find_nodes("**/next")?, []);
        assert_eq!(harness.find_nodes("stage/side")?, [NodeId::from(old)]);
        assert_eq!(color(&mut harness, "old")?, PANEL);
        assert!(harness.locate("new").is_none());
        Ok(())
    }

    #[test]
    #[should_panic(expected = "node name")]
    fn a_name_that_no_path_can_hold_panics() {
        drop(Leaf::new("mark").named("Bad Name"));
    }
}
