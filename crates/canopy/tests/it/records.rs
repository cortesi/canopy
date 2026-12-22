//! Values with a named Luau type: how they cross between Rust and Luau, and
//! what the script API declares for them.

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, marker::PhantomData};

    use canopy::{
        Canopy, CanopyBuilder, NodeId, Register, ScriptRecord, Setup, Widget,
        commands::{ArgValue, CommandError, CommandType, FromArgValue, ToArgValue},
        derive_commands,
        error::{Result, ScriptErrorKind},
        testing::harness::Harness,
    };

    /// One line of an order.
    #[derive(Clone, Debug, PartialEq, ScriptRecord)]
    struct Item {
        /// What to send.
        name: String,
        /// How many to send. The default is none.
        #[script(default)]
        count: u32,
    }

    /// An order that a script places.
    #[derive(Clone, Debug, PartialEq, ScriptRecord)]
    struct Order {
        /// The node that placed it.
        from: NodeId,
        /// The first item.
        first: Item,
        items: Vec<Item>,
        note: Option<String>,
        r#type: Option<Kind>,
        prices: BTreeMap<String, f64>,
        extra: ArgValue,
    }

    /// The kind of an order.
    #[derive(Clone, Debug, PartialEq, ScriptRecord)]
    struct Kind {
        fast: Option<bool>,
    }

    /// A widget that keeps the last order.
    #[derive(Default)]
    struct Desk {
        /// The last order.
        order: Option<Order>,
    }

    #[derive_commands]
    impl Desk {
        /// Place an order.
        #[command]
        fn place(&mut self, order: Order) {
            self.order = Some(order);
        }

        /// Return the last order.
        #[command]
        fn last(&self) -> Option<Order> {
            self.order.clone()
        }

        /// Return the items that a script gives.
        #[command]
        fn echo(&self, items: Vec<Item>) -> Vec<Item> {
            items
        }

        /// Return the kind that a script gives.
        #[command]
        fn kind(&self, kind: Kind) -> Kind {
            kind
        }
    }

    impl Widget for Desk {}

    impl Register for Desk {
        fn register(setup: &mut Setup) -> Result<()> {
            setup.add_commands::<Self>()
        }
    }

    /// Build a harness with a desk at its root.
    fn desk() -> Result<Harness> {
        Harness::builder(Desk::default())
            .register::<Desk>()
            .size(10, 1)
            .build()
    }

    /// Return a table with these fields.
    fn table<const N: usize>(fields: [(&str, ArgValue); N]) -> ArgValue {
        ArgValue::Map(BTreeMap::from(
            fields.map(|(name, value)| (name.to_string(), value)),
        ))
    }

    #[test]
    fn a_record_crosses_to_luau_and_back() -> Result<()> {
        let mut harness = desk()?;
        harness.script(
            r#"
            desk.place({
                from = canopy.root(),
                first = { name = "nut", count = 3 },
                items = { { name = "bolt" }, { name = "cog", count = 2 } },
                type = { fast = true },
                prices = { nut = 0.5 },
            })
            local last = desk.last()
            assert(last ~= nil)
            assert(last.from == canopy.root())
            assert(last.first.name == "nut" and last.first.count == 3)
            assert(last.items[1].name == "bolt" and last.items[1].count == 0)
            assert(last.items[2].count == 2)
            assert(last.note == nil)
            assert(last.type ~= nil and last.type.fast == true)
            assert(last.prices.nut == 0.5)
            desk.place(last)
            "#,
        )?;
        let root = harness.root;
        let order = harness.with_root_widget::<Desk, _>(|desk| desk.order.clone());
        let order = order.expect("the script placed an order");
        let item = |name: &str, count| Item {
            name: name.to_string(),
            count,
        };
        assert_eq!(
            order,
            Order {
                from: root,
                first: item("nut", 3),
                items: vec![item("bolt", 0), item("cog", 2)],
                note: None,
                r#type: Some(Kind { fast: Some(true) }),
                prices: BTreeMap::from([("nut".to_string(), 0.5)]),
                extra: ArgValue::Null,
            }
        );
        let encoded = order.clone().to_arg_value();
        assert_eq!(Order::from_arg_value(&encoded).unwrap(), order);
        Ok(())
    }

    #[test]
    fn an_absent_field_is_nil_or_its_default() -> Result<()> {
        let kind = Kind { fast: None };
        for empty in [table([]), ArgValue::Array(vec![])] {
            assert_eq!(Kind::from_arg_value(&empty).unwrap(), kind);
        }
        assert_eq!(kind.to_arg_value(), table([("fast", ArgValue::Null)]));
        // A nil field is an absent one, also for a field with a default.
        let item = table([
            ("name", ArgValue::String("nut".into())),
            ("count", ArgValue::Null),
        ]);
        assert_eq!(Item::from_arg_value(&item).unwrap().count, 0);
        assert_eq!(
            desk()?
                .canopy
                .eval_script("return desk.kind({}).fast == nil")?,
            ArgValue::Bool(true)
        );
        Ok(())
    }

    /// Return the message of the error that `items` give as a list of items.
    fn refusal(items: &[ArgValue]) -> String {
        Vec::<Item>::from_arg_value(&ArgValue::Array(items.to_vec()))
            .unwrap_err()
            .at("items")
            .to_string()
    }

    #[test]
    fn a_wrong_record_names_the_place_and_the_reason() {
        let name = || ("name", ArgValue::String("nut".into()));
        let good = table([name()]);
        assert_eq!(
            refusal(&[good.clone(), table([])]),
            "conversion error for parameter `items[2].name`: missing field"
        );
        assert_eq!(
            refusal(&[table([("name", ArgValue::Null)])]),
            "conversion error for parameter `items[1].name`: missing field"
        );
        assert_eq!(
            refusal(&[good.clone(), table([name(), ("colour", ArgValue::Null)])]),
            "conversion error for parameter `items[2]`: unknown field `colour`; expected one of \
             name, count"
        );
        assert_eq!(
            refusal(&[table([("name", ArgValue::Int(4))])]),
            "type mismatch for parameter `items[1].name`: expected String, got Int"
        );
        assert_eq!(
            refusal(&[table([name(), ("count", ArgValue::Bool(true))])]),
            "type mismatch for parameter `items[1].count`: expected u32, got Bool"
        );
        assert_eq!(
            refusal(&[table([name(), ("count", ArgValue::Int(-1))])]),
            "conversion error for parameter `items[1].count`: value -1 out of range for u32"
        );
        assert_eq!(
            refusal(&[good, ArgValue::Bool(true)]),
            "type mismatch for parameter `items[2]`: expected Item, got Bool"
        );
        assert_eq!(
            refusal(&[ArgValue::Array(vec![ArgValue::Int(1)])]),
            "type mismatch for parameter `items[1]`: expected Item, got Array"
        );
    }

    #[test]
    fn a_script_gets_the_path_of_a_wrong_field() -> Result<()> {
        let mut harness = desk()?;
        let error = harness
            .script(r#"canopy.call_focus("desk::echo", { { name = "nut" }, { name = 4 } })"#)
            .expect_err("a number is not a name");
        assert_eq!(error.script_kind(), ScriptErrorKind::TypeMismatch);
        assert!(error.to_string().contains("`items[2].name`"), "{error}");

        // The type checker accepts a table with a field too many.
        let error = harness
            .script(r#"desk.echo({ { name = "nut", colour = 1 } })"#)
            .expect_err("an item has no such field");
        assert_eq!(error.script_kind(), ScriptErrorKind::Conversion);
        assert!(
            error.to_string().contains("unknown field `colour`"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn the_api_declares_a_record_with_its_documentation() -> Result<()> {
        let harness = desk()?;
        let api = harness.canopy.script_api()?;
        let start = api.find("--- One line of an order.").expect("documented");
        let end = start + api[start..].find('}').expect("a table type");
        assert_eq!(
            &api[start..=end],
            r#"--- One line of an order.
export type Item = {
    --- What to send.
    name: string,
    --- How many to send. The default is none.
    count: number?,
}"#
        );
        for field in [
            "from: NodeId,",
            "first: Item,",
            "items: {Item},",
            "note: string?,",
            r#"["type"]: Kind?,"#,
            "prices: { [string]: number },",
        ] {
            assert!(api.contains(field), "{field}: {api}");
        }
        assert_eq!(api.matches("export type Item = ").count(), 1);
        Ok(())
    }

    /// Types that share the name of a type elsewhere.
    mod other {
        use super::ScriptRecord;

        /// Another item.
        #[derive(Clone, Copy, ScriptRecord)]
        pub struct Item {
            /// Its weight.
            pub weight: u32,
        }

        /// A name that Canopy has.
        #[derive(Clone, Copy, ScriptRecord)]
        pub struct Rect {
            /// Its angle.
            pub angle: u32,
        }
    }

    /// A widget that takes a type whose name another widget uses.
    struct Clash;

    #[derive_commands]
    impl Clash {
        #[command]
        fn weigh(&self, item: other::Item) -> u32 {
            item.weight
        }
    }

    impl Widget for Clash {}

    /// A widget that takes two types of one name by itself.
    struct Alone;

    #[derive_commands]
    impl Alone {
        #[command]
        fn send(&self, _item: Item) {}

        #[command]
        fn weigh(&self, items: Vec<other::Item>) -> Vec<other::Item> {
            items
        }
    }

    impl Widget for Alone {}

    /// A generic widget, whose types agree on every name of its command.
    struct Holder<T>(PhantomData<T>);

    #[derive_commands]
    impl<T: ToArgValue + FromArgValue + CommandType + 'static> Holder<T> {
        #[command]
        fn hold(&self, value: T) -> T {
            value
        }
    }

    impl<T: 'static> Widget for Holder<T> {}

    /// A widget that takes a type with a name of Canopy.
    struct Turned;

    #[derive_commands]
    impl Turned {
        #[command]
        fn turn(&self, rect: other::Rect) -> u32 {
            rect.angle
        }
    }

    impl Widget for Turned {}

    /// Build an application with the commands that `setup` adds.
    fn app(setup: impl FnOnce(&mut Setup) -> Result<()> + 'static) -> Result<Canopy> {
        CanopyBuilder::new().configure(setup).build()
    }

    /// Return why an application with the commands that `setup` adds does not
    /// build.
    fn build_error(setup: impl FnOnce(&mut Setup) -> Result<()> + 'static) -> String {
        app(setup).err().expect("the build fails").to_string()
    }

    #[test]
    fn two_types_of_one_name_fail_the_build() {
        let this = module_path!();
        for error in [
            build_error(|setup| setup.add_commands::<Alone>()),
            build_error(|setup| {
                setup.add_commands::<Alone>()?;
                setup.add_commands::<Clash>()
            }),
            build_error(|setup| {
                setup.add_commands::<Desk>()?;
                setup.add_commands::<Clash>()
            }),
            build_error(|setup| {
                setup.add_commands::<Holder<Item>>()?;
                setup.add_commands::<Holder<other::Item>>()
            }),
        ] {
            assert!(error.contains("are named `Item`"), "{error}");
            for owner in [format!("{this}::Item"), format!("{this}::other::Item")] {
                assert!(error.contains(&owner), "{owner}: {error}");
            }
        }
        let error = build_error(|setup| setup.add_commands::<Turned>());
        let owners = format!("are named `Rect`: the `canopy` module and {this}::other::Rect");
        assert!(error.contains(&owners), "{error}");
    }

    #[test]
    fn a_type_of_one_name_serves_several_widgets() -> Result<()> {
        /// A second widget that takes the same record.
        struct Mirror;

        #[derive_commands]
        impl Mirror {
            #[command]
            fn show(&self, item: Item) -> String {
                item.name
            }
        }

        impl Widget for Mirror {}

        let mut canopy = app(|setup| {
            setup.add_commands::<Desk>()?;
            setup.add_commands::<Mirror>()
        })?;
        canopy.with_root_context(|ctx| ctx.add_child(ctx.node_id(), Mirror))?;
        assert_eq!(
            canopy.eval_script(r#"return mirror.show({ name = "nut" })"#)?,
            ArgValue::String("nut".into())
        );
        Ok(())
    }

    #[test]
    fn a_dead_node_in_a_record_is_refused() -> Result<()> {
        let mut harness = desk()?;
        let node = harness.canopy.with_root_context(|ctx| {
            let node = NodeId::from(ctx.add_child(ctx.node_id(), Desk::default())?);
            ctx.remove_subtree(node)?;
            Ok(node)
        })?;
        let order = Order {
            from: node,
            first: Item {
                name: "nut".into(),
                count: 1,
            },
            items: vec![],
            note: None,
            r#type: None,
            prices: BTreeMap::new(),
            extra: ArgValue::Null,
        };
        let result = harness
            .canopy
            .with_root_context(|ctx| Ok(ctx.dispatch(&Desk::call_place(order))))?;
        assert!(
            matches!(result, Err(CommandError::InvalidNode { id }) if id == node),
            "{result:?}"
        );
        Ok(())
    }
}
