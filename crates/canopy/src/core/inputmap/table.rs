//! Tables of framework keys, which a widget type installs as it registers.

use super::{
    BindingAction, BindingOptions, BindingPhase, BindingTier, FrameworkBindingGroup, InputMap,
    InputSpec, NavIntent,
};
use crate::{
    error::Result,
    input::{key::Key, mouse::Mouse},
    path::PathFilter,
};

/// A table of framework keys that share a group and a path.
///
/// [`Setup::keys`](crate::Setup::keys) starts a table, and [`KeyTable::bind`]
/// installs it. A bad key or mouse spec does not interrupt the chain: `bind`
/// returns the first one.
#[must_use = "a key table installs nothing until `bind`"]
pub struct KeyTable<'s> {
    /// Registry that takes the table.
    map: &'s mut InputMap,
    /// Group that the bindings join.
    group: FrameworkBindingGroup,
    /// Nodes that offer the bindings.
    path: Result<PathFilter>,
    /// Phase of the commands, when the table sets one.
    phase: Option<BindingPhase>,
    /// Entries with distinct inputs, or the first bad spec.
    entries: Result<Vec<Entry>>,
}

/// One entry of a key table.
struct Entry {
    /// Normalized input.
    input: InputSpec,
    /// What help says of the binding.
    description: String,
    /// What the binding runs.
    action: BindingAction,
}

impl<'s> KeyTable<'s> {
    /// Start an empty table for `group` on the nodes that `path` selects.
    pub(crate) fn new(map: &'s mut InputMap, group: FrameworkBindingGroup, path: &str) -> Self {
        Self {
            map,
            group,
            path: path.parse(),
            phase: None,
            entries: Ok(Vec::new()),
        }
    }

    /// Add the navigation keys of a list whose rows are called `item`.
    ///
    /// Up and `k`, Down and `j`, PageUp, PageDown and Space, Home and `g`, and
    /// End and `G` offer the navigation intents. Help describes them as
    /// "Previous {item}", "Next {item}", "Page up", "Page down",
    /// "First {item}", and "Last {item}". Intents run before the widget, so
    /// the letters and Space are text only where the widget declines the
    /// intents, as a list does while its filter is open.
    pub fn nav(self, item: &str) -> Self {
        self.navigation(&format!("Previous {item}"), &format!("Next {item}"), item)
    }

    /// Add the keys of [`KeyTable::nav`] for a view of `item`s without a
    /// selection. Help describes the first four as "Scroll up" and
    /// "Scroll down".
    pub fn scroll(self, item: &str) -> Self {
        self.navigation("Scroll up", "Scroll down", item)
    }

    /// Bind one key spec, such as `Enter` or `ctrl-c`, to a command or an
    /// intent. It replaces an earlier entry of this table for the same key, so
    /// a table can take over one of the navigation keys.
    ///
    /// `Escape` closes, declines, or goes back in every framework table that
    /// binds it, because it is the user's way out of the modal. A script can
    /// thus give its action a second key, but cannot take `Escape` from it.
    pub fn key(
        self,
        key: &str,
        description: impl Into<String>,
        action: impl Into<BindingAction>,
    ) -> Self {
        let input = Key::parse_spec(key).map(InputSpec::Key);
        self.entry(input.map_err(Into::into), description.into(), action.into())
    }

    /// Bind one mouse spec, such as `LeftDown`, to a command. It replaces an
    /// earlier entry of this table for the same spec.
    pub fn mouse(
        self,
        mouse: &str,
        description: impl Into<String>,
        action: impl Into<BindingAction>,
    ) -> Self {
        let input = Mouse::parse_spec(mouse).map(InputSpec::Mouse);
        self.entry(input.map_err(Into::into), description.into(), action.into())
    }

    /// Run the commands of the whole table before the widget sees the input.
    ///
    /// Without this they run after the widget, so a key that a field takes as
    /// text never runs them. Intents always run before the widget.
    pub fn before_widget(mut self) -> Self {
        self.phase = Some(BindingPhase::BeforeWidget);
        self
    }

    /// Install the table.
    ///
    /// The same table again changes nothing. A bad path or spec, and a
    /// different binding in the group for the same input and path, are errors,
    /// and an error installs nothing of the table.
    pub fn bind(self) -> Result<()> {
        let Self {
            map,
            group,
            path,
            phase,
            entries,
        } = self;
        let (path, entries) = (path?, entries?);
        let installed = map.records.len();
        for entry in entries {
            let options = BindingOptions {
                path: Some(path.clone()),
                phase,
                ..BindingOptions::new(BindingTier::Framework(group), entry.description)
            };
            if let Err(error) = map.bind(entry.input, options, entry.action) {
                // A framework binding replaces no record, so the records past
                // the old end are the ones of this table.
                map.records.truncate(installed);
                return Err(error);
            }
        }
        Ok(())
    }

    /// Add the navigation keys, which help describes with `up` and `down` for
    /// one step and with `item` for the two ends.
    fn navigation(self, up: &str, down: &str, item: &str) -> Self {
        let (first, last) = (format!("First {item}"), format!("Last {item}"));
        let keys: [(&str, &str, NavIntent); 11] = [
            ("Up", up, NavIntent::Up),
            ("k", up, NavIntent::Up),
            ("Down", down, NavIntent::Down),
            ("j", down, NavIntent::Down),
            ("PageUp", "Page up", NavIntent::PageUp),
            ("PageDown", "Page down", NavIntent::PageDown),
            ("Space", "Page down", NavIntent::PageDown),
            ("Home", &first, NavIntent::First),
            ("g", &first, NavIntent::First),
            ("End", &last, NavIntent::Last),
            ("G", &last, NavIntent::Last),
        ];
        keys.into_iter()
            .fold(self, |table, (key, description, intent)| {
                table.key(key, description, intent)
            })
    }

    /// Add one entry in place of the entry for the same input, or keep the
    /// first error.
    fn entry(
        mut self,
        input: Result<InputSpec>,
        description: String,
        action: BindingAction,
    ) -> Self {
        self.entries = self.entries.and_then(|mut entries| {
            let input = input?.normalize();
            let entry = Entry {
                input,
                description,
                action,
            };
            match entries.iter_mut().find(|held| held.input == input) {
                Some(held) => *held = entry,
                None => entries.push(entry),
            }
            Ok(entries)
        });
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        commands::{CommandArgs, CommandCall, CommandId},
        core::inputmap::BindingRecord,
    };

    /// Group of the tables under test.
    const GROUP: FrameworkBindingGroup = FrameworkBindingGroup::new("test.table");
    /// Path of the tables under test.
    const PATH: &str = "**/panel/**/";

    /// Call the command `id`.
    fn call(id: &'static str) -> CommandCall {
        CommandCall {
            id: CommandId(id),
            args: CommandArgs::default(),
            target: None,
        }
    }

    /// Start a table for the group and path under test.
    fn table(map: &mut InputMap) -> KeyTable<'_> {
        KeyTable::new(map, GROUP, PATH)
    }

    /// Return the input, description, and action of each record, in order.
    fn rows(map: &InputMap) -> Vec<(String, &str, BindingAction)> {
        map.bindings()
            .iter()
            .map(|record| {
                (
                    record.input.to_string(),
                    record.description.as_str(),
                    record.action.clone(),
                )
            })
            .collect()
    }

    /// Return the record that binds `spec`.
    fn record<'a>(map: &'a InputMap, spec: &str) -> Result<&'a BindingRecord> {
        let input = InputSpec::Key(Key::parse_spec(spec)?);
        Ok(map
            .bindings()
            .iter()
            .find(|record| record.input == input)
            .expect("the key is bound"))
    }

    #[test]
    fn the_navigation_keys_share_their_intents_and_name_the_item() -> Result<()> {
        let expected = |up: &str, down: &str| {
            [
                ("Up", up, NavIntent::Up),
                ("k", up, NavIntent::Up),
                ("Down", down, NavIntent::Down),
                ("j", down, NavIntent::Down),
                ("PageUp", "Page up", NavIntent::PageUp),
                ("PageDown", "Page down", NavIntent::PageDown),
                ("Space", "Page down", NavIntent::PageDown),
                ("Home", "First entry", NavIntent::First),
                ("g", "First entry", NavIntent::First),
                ("End", "Last entry", NavIntent::Last),
                ("G", "Last entry", NavIntent::Last),
            ]
            .map(|(key, description, nav)| {
                let key = Key::parse_spec(key).expect("a valid key");
                let action = BindingAction::from(nav);
                (key.to_string(), description.to_string(), action)
            })
            .to_vec()
        };
        let bound = |map: &InputMap| -> Vec<(String, String, BindingAction)> {
            rows(map)
                .into_iter()
                .map(|(input, description, action)| (input, description.to_string(), action))
                .collect()
        };

        let mut map = InputMap::new();
        table(&mut map).nav("entry").bind()?;
        assert_eq!(bound(&map), expected("Previous entry", "Next entry"));
        let mut map = InputMap::new();
        table(&mut map).scroll("entry").bind()?;
        assert_eq!(bound(&map), expected("Scroll up", "Scroll down"));

        let first = &map.bindings()[0];
        assert_eq!(first.tier, BindingTier::Framework(GROUP));
        assert_eq!(first.path_filter(), PATH);
        assert!(first.show_in_help);
        Ok(())
    }

    #[test]
    fn a_later_entry_replaces_the_one_for_the_same_input() -> Result<()> {
        let mut map = InputMap::new();
        table(&mut map)
            .nav("row")
            .key("Space", "Activate", call("test::activate"))
            .mouse("LeftDown", "Press", call("test::press"))
            .mouse("LeftDown", "Activate", call("test::activate"))
            .bind()?;
        assert_eq!(map.bindings().len(), 12);
        let space = record(&map, "Space")?;
        assert_eq!(space.description, "Activate");
        assert_eq!(space.action, call("test::activate").into());
        assert_eq!(record(&map, "PageDown")?.description, "Page down");
        assert_eq!(
            rows(&map).last(),
            Some(&(
                Mouse::parse_spec("LeftDown")?.to_string(),
                "Activate",
                call("test::activate").into()
            ))
        );
        Ok(())
    }

    #[test]
    fn a_table_sets_when_its_commands_run() -> Result<()> {
        for (early, phase) in [
            (false, BindingPhase::AfterWidget),
            (true, BindingPhase::BeforeWidget),
        ] {
            let mut map = InputMap::new();
            let table = table(&mut map).key("j", "Down", NavIntent::Down).key(
                "Enter",
                "Accept",
                call("test::accept"),
            );
            if early {
                table.before_widget().bind()?;
            } else {
                table.bind()?;
            }
            assert_eq!(record(&map, "Enter")?.phase, phase);
            assert_eq!(
                record(&map, "j")?.phase,
                BindingPhase::BeforeWidget,
                "an intent always runs first"
            );
        }
        Ok(())
    }

    #[test]
    fn a_bad_table_installs_nothing_and_a_repeated_one_changes_nothing() -> Result<()> {
        let mut map = InputMap::new();
        table(&mut map).bind()?;
        assert!(map.bindings().is_empty(), "an empty table binds nothing");

        let bad = [
            table(&mut map)
                .nav("row")
                .key("NoSuchKey", "Bad", call("test::bad"))
                .key("x", "Good", call("test::good"))
                .bind(),
            table(&mut map)
                .nav("row")
                .mouse("NoSuchButton", "Bad", call("test::bad"))
                .bind(),
            KeyTable::new(&mut map, GROUP, "**bad").nav("row").bind(),
            // An intent takes a key only, which the registry finds out late.
            table(&mut map)
                .nav("row")
                .mouse("LeftDown", "Bad", NavIntent::Down)
                .bind(),
        ];
        for (index, result) in bad.into_iter().enumerate() {
            assert!(result.is_err(), "table {index} is bad");
        }
        assert!(map.bindings().is_empty());

        let install = |map: &mut InputMap| {
            table(map)
                .key("Enter", "Accept", call("test::accept"))
                .bind()
        };
        install(&mut map)?;
        let id = record(&map, "Enter")?.id;
        install(&mut map)?;
        assert_eq!(map.bindings().len(), 1);
        assert_eq!(record(&map, "Enter")?.id, id);

        assert!(
            table(&mut map)
                .key("x", "Other", call("test::other"))
                .key("Enter", "Accept", call("test::other"))
                .bind()
                .is_err(),
            "another action holds the key"
        );
        assert_eq!(map.bindings().len(), 1, "the conflict installs no key");
        Ok(())
    }
}
