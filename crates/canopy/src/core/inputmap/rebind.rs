//! Moves of bindings from one key to other keys.

use std::iter;

use super::{
    BindingId, BindingRecord, BindingSelector, BindingTier, FrameworkBindingGroup, InputMap,
    InputSpec,
};
use crate::{
    error::{Error, Result},
    input::key::{Empty, Key, KeyCode},
};

/// The key that leaves a modal in every framework table that binds it.
const WAY_OUT: Key = Key {
    mods: Empty,
    key: KeyCode::Esc,
};

impl InputMap {
    /// Move each binding of the key `from` that `selector` matches to every key
    /// of `to`. Return the new identifiers in the order of the matches, and for
    /// each match in the order of `to`.
    ///
    /// A binding keeps its action, description, path, tier, phase, and help
    /// visibility. It gets a new identifier for each key, so it ranks as the
    /// newest binding, and its source becomes `source`. When `to` contains
    /// `from`, the binding also stays on its old key. The copies of a script
    /// binding share one callback.
    ///
    /// A selector whose tier is a framework group moves keys of that group.
    /// Escape is the user's way out of a modal, so it never leaves its group,
    /// and no other framework key moves onto it.
    ///
    /// An error changes no binding. It is an error when nothing matches, when
    /// `to` is empty or lists a key twice, and when another binding of the same
    /// tier and path holds a key of `to`.
    pub(crate) fn rebind(
        &mut self,
        from: Key,
        to: &[Key],
        selector: &BindingSelector,
        source: Option<&str>,
    ) -> Result<Vec<BindingId>> {
        let from = from.normalize();
        let to = distinct_keys(to)?;
        let moves = |record: &BindingRecord| {
            record.input == InputSpec::Key(from) && selector.matches(record)
        };
        let matched = self
            .records
            .iter()
            .filter(|record| moves(record))
            .cloned()
            .collect::<Vec<_>>();
        if matched.is_empty() {
            return Err(self.nothing_moves(from, selector));
        }
        if let Some(BindingTier::Framework(group)) = selector.tier {
            check_way_out(from, &to, group)?;
        }
        let mut moved = Vec::with_capacity(matched.len() * to.len());
        for record in &matched {
            for key in &to {
                let input = InputSpec::Key(*key);
                let holder = self.records.iter().find(|held| {
                    held.input == input
                        && held.tier == record.tier
                        && held.path_filter() == record.path_filter()
                        && !moves(held)
                });
                if let Some(holder) = holder {
                    return Err(key_is_held(*key, holder));
                }
                moved.push(BindingRecord {
                    id: self.allocate_binding_id()?,
                    input,
                    source: source.map(str::to_string),
                    ..record.clone()
                });
            }
        }
        let ids = moved.iter().map(|record| record.id).collect();
        self.records.retain(|record| !moves(record));
        self.records.extend(moved);
        self.touch_bindings();
        Ok(ids)
    }

    /// Return the framework group called `name`, or an error that lists the
    /// groups of the application.
    pub(crate) fn framework_group(&self, name: &str) -> Result<FrameworkBindingGroup> {
        let mut groups = self
            .records
            .iter()
            .filter_map(|record| record.tier.framework_group())
            .collect::<Vec<_>>();
        if let Some(group) = groups.iter().find(|group| group.as_str() == name) {
            return Ok(*group);
        }
        groups.sort_by_key(|group| group.as_str());
        groups.dedup();
        let known = match groups.as_slice() {
            [] => "this application has none".to_string(),
            groups => format!("the groups are {}", join(groups)),
        };
        Err(Error::Invalid(format!(
            "unknown framework group `{name}`; {known}"
        )))
    }

    /// Return the error of a move that matches no binding of `from`.
    ///
    /// Without a framework group in the selector, it names the groups and modes
    /// that do bind the key, because the user can have meant one of them.
    fn nothing_moves(&self, from: Key, selector: &BindingSelector) -> Error {
        let mut message = format!("no binding of {from}");
        if let Some(tier) = &selector.tier {
            message.push_str(&format!(" in {}", place(tier)));
        }
        if let Some(path) = &selector.path {
            message.push_str(&format!(" matches path `{path}`"));
        }
        if !selector
            .tier
            .as_ref()
            .is_some_and(BindingTier::is_framework)
        {
            let mut places = self
                .records
                .iter()
                .filter(|record| record.input == InputSpec::Key(from))
                .filter(|record| selector.tier.as_ref() != Some(&record.tier))
                .filter(|record| {
                    matches!(
                        record.tier,
                        BindingTier::Framework(_) | BindingTier::Mode(_)
                    )
                })
                .map(|record| place(&record.tier))
                .collect::<Vec<_>>();
            places.sort();
            places.dedup();
            if !places.is_empty() {
                message.push_str(&format!("; it is bound in {}", join(&places)));
            }
        }
        Error::Invalid(message)
    }
}

/// Return `to` normalized, or an error when it is empty or lists a key twice.
fn distinct_keys(to: &[Key]) -> Result<Vec<Key>> {
    if to.is_empty() {
        return Err(Error::Invalid(
            "a binding needs at least one key to move to".to_string(),
        ));
    }
    let mut keys = Vec::with_capacity(to.len());
    for key in to {
        let key = key.normalize();
        if keys.contains(&key) {
            return Err(Error::Invalid(format!(
                "a binding cannot move to {key} twice"
            )));
        }
        keys.push(key);
    }
    Ok(keys)
}

/// Check that a move of the keys of `group` leaves Escape to every modal.
///
/// Escape stays in its own group. No other key moves onto it, because `group`
/// can rank before the group whose Escape leaves the modal.
fn check_way_out(from: Key, to: &[Key], group: FrameworkBindingGroup) -> Result<()> {
    let message = match (from == WAY_OUT, to.contains(&WAY_OUT)) {
        (true, false) => {
            let kept = iter::once("Escape".to_string())
                .chain(to.iter().map(Key::to_string))
                .map(|key| format!("{key:?}"))
                .collect::<Vec<_>>();
            format!(
                "Escape is the way out of group {group}; keep it, as in {{ {} }}",
                join(&kept)
            )
        }
        (false, true) => {
            "Escape is the way out of a modal; no framework key moves onto it".to_string()
        }
        (true, true) | (false, false) => return Ok(()),
    };
    Err(Error::Invalid(message))
}

/// Return the error of a move onto `key`, which `holder` keeps.
fn key_is_held(key: Key, holder: &BindingRecord) -> Error {
    let path = match holder.path_filter() {
        "" => String::new(),
        path => format!(" at path `{path}`"),
    };
    let remedy = if holder.tier.is_framework() {
        "move"
    } else {
        "unbind"
    };
    Error::Invalid(format!(
        "{key} is bound to '{}'{path}; {remedy} it first",
        holder.description
    ))
}

/// Return what a message calls the bindings of `tier`.
fn place(tier: &BindingTier) -> String {
    match tier {
        BindingTier::Framework(group) => format!("group {group}"),
        BindingTier::Mode(mode) => format!("mode {mode}"),
        BindingTier::Global | BindingTier::Default => format!("the {} tier", tier.label()),
    }
}

/// Join the items of a list in a message.
fn join(items: &[impl ToString]) -> String {
    items
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        commands::{CommandArgs, CommandCall, CommandId},
        core::inputmap::{BindingAction, BindingOptions, BindingPhase, KeyTable, NavIntent},
        input::mouse::Mouse,
        script::LuauFunctionId,
    };

    /// Group whose Escape closes its modal.
    const PICKER: FrameworkBindingGroup = FrameworkBindingGroup::new("picker");
    /// Group without an Escape.
    const EXTRA: FrameworkBindingGroup = FrameworkBindingGroup::new("extra");
    /// Path of the framework keys.
    const PATH: &str = "**/picker/**/";

    /// Parse a valid key spec.
    fn key(spec: &str) -> Key {
        Key::parse_spec(spec).expect("a valid key spec")
    }

    /// Bind `spec` in `tier` at `path`, which is empty for none, to the
    /// callback `callback`.
    fn bind(
        map: &mut InputMap,
        tier: BindingTier,
        spec: &str,
        path: &str,
        callback: u64,
    ) -> Result<BindingId> {
        let mut options = BindingOptions::new(tier, format!("Run {callback}"));
        options.path = (!path.is_empty()).then(|| path.parse()).transpose()?;
        options.source = Some("old".to_string());
        let action = BindingAction::Script(LuauFunctionId::for_test(callback));
        Ok(map.bind(InputSpec::Key(key(spec)), options, action)?.0)
    }

    /// Install the framework keys of the two groups.
    fn install_groups(map: &mut InputMap) -> Result<()> {
        let call = |id: &'static str| CommandCall {
            id: CommandId(id),
            args: CommandArgs::default(),
            target: None,
        };
        KeyTable::new(map, PICKER, PATH)
            .key("Escape", "Close", call("picker::cancel"))
            .key("/", "Filter", call("picker::filter"))
            .key("j", "Next entry", NavIntent::Down)
            .bind()?;
        KeyTable::new(map, EXTRA, PATH)
            .key("d", "Delete", call("extra::delete"))
            .bind()
    }

    /// Select the bindings of `tier` at every path.
    fn in_tier(tier: BindingTier) -> BindingSelector {
        BindingSelector {
            tier: Some(tier),
            path: None,
        }
    }

    /// Return the key, tier, path, and description of each record, in order.
    fn rows(map: &InputMap) -> Vec<String> {
        map.bindings()
            .iter()
            .map(|record| {
                format!(
                    "{} | {} | {} | {}",
                    record.input,
                    place(&record.tier),
                    record.path_filter(),
                    record.description
                )
            })
            .collect()
    }

    #[test]
    fn a_move_takes_every_path_and_tier_outside_the_modes() -> Result<()> {
        let mut map = InputMap::new();
        install_groups(&mut map)?;
        let old = [
            bind(&mut map, BindingTier::Default, "d", "", 1)?,
            bind(&mut map, BindingTier::Default, "d", "log/", 2)?,
            bind(&mut map, BindingTier::Global, "d", "", 3)?,
        ];
        bind(&mut map, BindingTier::Mode("copy".to_string()), "d", "", 4)?;
        map.bind(
            Mouse::parse_spec("ScrollUp")?.into(),
            BindingOptions::new(BindingTier::Default, "Wheel"),
            BindingAction::Script(LuauFunctionId::for_test(5)),
        )?;
        let generation = map.input_generation();

        let selector = BindingSelector::default();
        let moved = map.rebind(key("d"), &[key("x")], &selector, Some("new"))?;
        assert_eq!(
            rows(&map)[3..],
            [
                "d | group extra | **/picker/**/ | Delete",
                "d | mode copy |  | Run 4",
                "ScrollUp | the default tier |  | Wheel",
                "x | the default tier |  | Run 1",
                "x | the default tier | log/ | Run 2",
                "x | the global tier | /**/ | Run 3",
            ]
        );
        let ids = map.bindings()[6..]
            .iter()
            .map(|record| record.id)
            .collect::<Vec<_>>();
        assert_eq!(ids, moved);
        assert!(moved.iter().min() > old.iter().max(), "a move is newest");
        assert!(old.iter().all(|id| map.binding(*id).is_none()));
        assert_ne!(map.input_generation(), generation, "observers resync");
        Ok(())
    }

    #[test]
    fn a_moved_binding_keeps_all_but_its_key_and_source() -> Result<()> {
        let mut map = InputMap::new();
        map.bind(
            InputSpec::Key('d'.into()),
            BindingOptions::new(BindingTier::Default, "Delete")
                .with_path("log/".parse()?)
                .with_phase(BindingPhase::BeforeWidget)
                .hidden(),
            BindingAction::Script(LuauFunctionId::for_test(1)),
        )?;
        let before = map.bindings()[0].clone();
        // The first key is `X` as a terminal can report it.
        let to = [key("shift-x"), key("d")];
        let ids = map.rebind(key("d"), &to, &BindingSelector::default(), Some("new"))?;
        for ((record, id), spec) in map.bindings().iter().zip(ids).zip(["X", "d"]) {
            let expected = BindingRecord {
                id,
                input: InputSpec::Key(key(spec)),
                source: Some("new".to_string()),
                ..before.clone()
            };
            assert_eq!(format!("{record:?}"), format!("{expected:?}"));
        }
        assert_eq!(map.bindings().len(), 2, "one binding for each key");
        Ok(())
    }

    #[test]
    fn a_selector_limits_a_move_to_a_path_a_mode_or_a_group() -> Result<()> {
        let mut map = InputMap::new();
        install_groups(&mut map)?;
        bind(&mut map, BindingTier::Default, "d", "log/", 1)?;
        bind(&mut map, BindingTier::Default, "d", "tree/", 2)?;
        bind(&mut map, BindingTier::Mode("copy".to_string()), "d", "", 3)?;
        let at_log = BindingSelector {
            tier: None,
            path: Some("log/".to_string()),
        };
        let copy = in_tier(BindingTier::Mode("copy".to_string()));
        let extra = in_tier(BindingTier::Framework(EXTRA));
        for (selector, to) in [(at_log, "x"), (copy, "y"), (extra, "z")] {
            assert_eq!(map.rebind(key("d"), &[key(to)], &selector, None)?.len(), 1);
        }
        assert_eq!(
            rows(&map)[3..],
            [
                "d | the default tier | tree/ | Run 2",
                "x | the default tier | log/ | Run 1",
                "y | mode copy |  | Run 3",
                "z | group extra | **/picker/**/ | Delete",
            ]
        );
        Ok(())
    }

    #[test]
    fn a_failed_move_changes_no_binding() -> Result<()> {
        let mut map = InputMap::new();
        install_groups(&mut map)?;
        bind(&mut map, BindingTier::Default, "d", "", 1)?;
        bind(&mut map, BindingTier::Default, "d", "log/", 2)?;
        bind(&mut map, BindingTier::Default, "x", "log/", 3)?;
        bind(&mut map, BindingTier::Mode("copy".to_string()), "j", "", 4)?;
        let picker = || in_tier(BindingTier::Framework(PICKER));
        let anywhere = BindingSelector::default;
        let at = |path: &str| BindingSelector {
            tier: None,
            path: Some(path.to_string()),
        };
        let before = format!("{:?}", map.bindings());
        for (from, to, selector, expected) in [
            ("d", vec![], anywhere(), "needs at least one key to move to"),
            ("d", vec!["y", "y"], anywhere(), "cannot move to y twice"),
            (
                "d",
                vec!["shift-a", "A"],
                anywhere(),
                "cannot move to A twice",
            ),
            (
                "d",
                vec!["y"],
                at("tree/"),
                "no binding of d matches path `tree/`; it is bound in group extra",
            ),
            (
                "j",
                vec!["y"],
                anywhere(),
                "no binding of j; it is bound in group picker, mode copy",
            ),
            ("k", vec!["y"], picker(), "no binding of k in group picker"),
            // The first match could move, and the second one cannot.
            (
                "d",
                vec!["y", "x"],
                anywhere(),
                "x is bound to 'Run 3' at path `log/`; unbind it first",
            ),
            (
                "j",
                vec!["/"],
                picker(),
                "/ is bound to 'Filter' at path `**/picker/**/`; move it first",
            ),
        ] {
            let to = to.into_iter().map(key).collect::<Vec<_>>();
            let error = map
                .rebind(key(from), &to, &selector, None)
                .expect_err("the move should fail")
                .to_string();
            assert!(error.ends_with(expected), "{expected}: {error}");
            assert_eq!(format!("{:?}", map.bindings()), before, "{expected}");
        }
        Ok(())
    }

    #[test]
    fn escape_stays_the_way_out_of_a_modal() -> Result<()> {
        let mut map = InputMap::new();
        install_groups(&mut map)?;
        bind(&mut map, BindingTier::Default, "Escape", "", 1)?;
        let picker = in_tier(BindingTier::Framework(PICKER));
        let extra = in_tier(BindingTier::Framework(EXTRA));
        for (from, to, selector, expected) in [
            (
                "Escape",
                vec!["F10"],
                &picker,
                r#"Escape is the way out of group picker; keep it, as in { "Escape", "F10" }"#,
            ),
            (
                "d",
                vec!["x", "Escape"],
                &extra,
                "Escape is the way out of a modal; no framework key moves onto it",
            ),
        ] {
            let to = to.into_iter().map(key).collect::<Vec<_>>();
            let error = map
                .rebind(key(from), &to, selector, None)
                .expect_err("the move should fail");
            assert!(error.to_string().ends_with(expected), "{error}");
        }

        let to = [key("Escape"), key("q")];
        map.rebind(key("Escape"), &to, &picker, None)?;
        map.rebind(key("q"), &[key("F10")], &picker, None)?;
        // An application binding is no way out of a modal.
        map.rebind(
            key("Escape"),
            &[key("x")],
            &BindingSelector::default(),
            None,
        )?;
        assert_eq!(
            rows(&map),
            [
                "/ | group picker | **/picker/**/ | Filter",
                "j | group picker | **/picker/**/ | Next entry",
                "d | group extra | **/picker/**/ | Delete",
                "Esc | group picker | **/picker/**/ | Close",
                "F10 | group picker | **/picker/**/ | Close",
                "x | the default tier |  | Run 1",
            ]
        );
        Ok(())
    }

    #[test]
    fn a_group_resolves_by_its_name() -> Result<()> {
        let mut map = InputMap::new();
        let unknown = |map: &InputMap| {
            map.framework_group("pickers")
                .expect_err("no group has this name")
                .to_string()
        };
        assert!(unknown(&map).contains("this application has none"));
        install_groups(&mut map)?;
        assert_eq!(map.framework_group("picker")?, PICKER);
        assert!(
            unknown(&map)
                .ends_with("unknown framework group `pickers`; the groups are extra, picker")
        );
        Ok(())
    }
}
