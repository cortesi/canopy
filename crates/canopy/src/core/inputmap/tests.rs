use std::panic::catch_unwind;

use proptest::{collection, prelude::*};

use super::*;
use crate::{
    commands::{CommandArgs, CommandCall, CommandId, CommandTarget},
    core::{
        id::{NodeArena, testing_node_id},
        world::modal::ModalBindings,
    },
    error::Result,
    input::{key, mouse::Mouse},
};

const HELP: FrameworkBindingGroup = FrameworkBindingGroup::new("root.help");
const OTHER: FrameworkBindingGroup = FrameworkBindingGroup::new("other.modal");

fn script(id: u64) -> LuauFunctionId {
    LuauFunctionId::for_test(id)
}

fn command(id: &'static str) -> CommandCall {
    CommandCall {
        id: CommandId(id),
        args: CommandArgs::default(),
        target: None,
    }
}

/// Install one framework command binding.
fn framework(
    map: &mut InputMap,
    input: impl Into<InputSpec>,
    options: BindingOptions,
    command: CommandCall,
) -> Result<BindingId> {
    map.bind(input.into(), options, BindingAction::Command(command))
        .map(|(id, _)| id)
}

fn bind_framework(
    map: &mut InputMap,
    group: FrameworkBindingGroup,
    input: impl Into<InputSpec>,
    path: &str,
    description: &str,
    command: CommandCall,
) -> Result<BindingId> {
    framework(
        map,
        input,
        BindingOptions {
            show_in_help: true,
            path: Some(path.parse()?),
            tier: BindingTier::Framework(group),
            description: description.to_string(),
            source: None,
            phase: Some(BindingPhase::AfterWidget),
        },
        command,
    )
}

fn bind(
    map: &mut InputMap,
    tier: BindingTier,
    key: impl Into<Key>,
    path: &str,
    description: &str,
    target: u64,
) -> Result<BindingId> {
    map.bind(
        InputSpec::Key(key.into()),
        BindingOptions {
            show_in_help: true,
            tier,
            path: if path.is_empty() {
                None
            } else {
                Some(path.parse()?)
            },
            description: description.to_string(),
            source: Some("test:1".to_string()),
            phase: Some(BindingPhase::AfterWidget),
        },
        BindingAction::Script(script(target)),
    )
    .map(|(id, _)| id)
}

fn target(map: &InputMap, path: &str, key: impl Into<Key>) -> Option<BindingAction> {
    map.resolve_match(&Path::from(path), InputSpec::Key(key.into()))
        .map(|binding| binding.action.clone())
}

#[test]
fn normalized_keys_share_one_registry_slot() -> Result<()> {
    let mut map = InputMap::new();
    bind(
        &mut map,
        BindingTier::Default,
        key::Shift + 'a',
        "",
        "Shifted A",
        1,
    )?;
    assert_eq!(
        target(&map, "/root", 'A'),
        Some(BindingAction::Script(script(1)))
    );
    assert_eq!(
        target(&map, "/root", key::Shift + 'A'),
        Some(BindingAction::Script(script(1)))
    );
    Ok(())
}

#[test]
fn resolution_uses_global_then_newest_mode_then_default() -> Result<()> {
    let mut map = InputMap::new();
    bind(&mut map, BindingTier::Default, 'a', "", "Default", 1)?;
    bind(
        &mut map,
        BindingTier::Mode("normal".to_string()),
        'a',
        "",
        "Normal",
        2,
    )?;
    bind(
        &mut map,
        BindingTier::Mode("modal".to_string()),
        'a',
        "",
        "Modal",
        3,
    )?;
    bind(&mut map, BindingTier::Global, '?', "/root/**/", "Help", 4)?;

    map.enter_mode("normal", ModeHolder::Root)?;
    map.enter_mode("modal", ModeHolder::Root)?;
    assert_eq!(
        target(&map, "/root/editor", 'a'),
        Some(BindingAction::Script(script(3)))
    );
    assert_eq!(
        target(&map, "/root/editor", '?'),
        Some(BindingAction::Script(script(4)))
    );
    assert_eq!(map.active_modes(), vec!["modal", "normal"]);

    map.leave_mode("modal", ModeHolder::Root)?;
    assert_eq!(
        target(&map, "/root/editor", 'a'),
        Some(BindingAction::Script(script(2)))
    );
    map.leave_mode("normal", ModeHolder::Root)?;
    assert_eq!(
        target(&map, "/root/editor", 'a'),
        Some(BindingAction::Script(script(1)))
    );
    Ok(())
}

#[test]
fn path_score_then_latest_insertion_selects_the_winner() -> Result<()> {
    let mut map = InputMap::new();
    bind(&mut map, BindingTier::Default, 'a', "editor", "Loose", 1)?;
    bind(
        &mut map,
        BindingTier::Default,
        'a',
        "editor/",
        "Anchored",
        2,
    )?;
    assert_eq!(
        target(&map, "/root/editor", 'a'),
        Some(BindingAction::Script(script(2)))
    );

    bind(&mut map, BindingTier::Default, 'a', "editor/", "Latest", 3)?;
    assert_eq!(
        target(&map, "/root/editor", 'a'),
        Some(BindingAction::Script(script(3)))
    );
    Ok(())
}

#[test]
fn global_bindings_require_both_path_anchors() {
    for path in ["root/**/", "/root/**", "root/**"] {
        let mut map = InputMap::new();
        assert!(bind(&mut map, BindingTier::Global, '?', path, "Help", 1).is_err());
    }
}

#[test]
fn framework_registration_is_idempotent_and_rejects_conflicts() -> Result<()> {
    let mut map = InputMap::new();
    let first = bind_framework(
        &mut map,
        HELP,
        InputSpec::Key('j'.into()),
        "/root/help/**/",
        "Scroll down",
        command("binding_list::scroll_down"),
    )?;
    let second = bind_framework(
        &mut map,
        HELP,
        InputSpec::Key('j'.into()),
        "/root/help/**/",
        "Scroll down",
        command("binding_list::scroll_down"),
    )?;
    assert_eq!(first, second);
    assert!(
        bind_framework(
            &mut map,
            HELP,
            InputSpec::Key('j'.into()),
            "/root/help/**/",
            "Different",
            command("binding_list::scroll_down"),
        )
        .is_err()
    );
    assert!(
        framework(
            &mut map,
            InputSpec::Key('j'.into()),
            BindingOptions {
                show_in_help: false,
                path: Some("/root/help/**/".parse()?),
                tier: BindingTier::Framework(HELP),
                description: "Scroll down".to_string(),
                source: None,
                phase: Some(BindingPhase::AfterWidget),
            },
            command("binding_list::scroll_down"),
        )
        .is_err(),
        "a record hidden from help differs from one shown"
    );
    Ok(())
}

#[test]
fn the_framework_tier_takes_no_script_and_scripts_take_no_framework_tier() -> Result<()> {
    let mut map = InputMap::new();
    let mut options = options("/root/help/**/", BindingPhase::AfterWidget);
    options.tier = BindingTier::Framework(HELP);
    assert!(
        map.bind(
            InputSpec::Key('j'.into()),
            options.clone(),
            BindingAction::Script(script(1)),
        )
        .is_err(),
        "nothing releases a framework script target"
    );
    assert!(
        validate_application_binding('j'.into(), &options, None).is_err(),
        "script validation rejects the framework tier"
    );
    assert!(map.bindings().is_empty());
    Ok(())
}

#[test]
fn modal_bindings_block_all_application_tiers() -> Result<()> {
    let mut map = InputMap::new();
    bind(&mut map, BindingTier::Default, 'j', "", "Application", 1)?;
    bind_framework(
        &mut map,
        HELP,
        InputSpec::Key('j'.into()),
        "/root/help/**/",
        "Help down",
        command("binding_list::scroll_down"),
    )?;
    bind_framework(
        &mut map,
        OTHER,
        InputSpec::Key('x'.into()),
        "/root/other/**/",
        "Other",
        command("other::close"),
    )?;

    map.set_modal_bindings(Some(ModalBindings {
        groups: vec![HELP],
        ..ModalBindings::default()
    }));
    assert_eq!(
        target(&map, "/root/help/binding_list", 'j'),
        Some(BindingAction::Command(command("binding_list::scroll_down")))
    );
    assert_eq!(target(&map, "/root/help/binding_list", 'x'), None);
    map.set_modal_bindings(Some(ModalBindings {
        groups: vec![OTHER],
        ..ModalBindings::default()
    }));
    assert_eq!(target(&map, "/root/help/binding_list", 'j'), None);
    map.set_modal_bindings(None);
    assert_eq!(map.active_framework_group(), None);
    assert_eq!(
        target(&map, "/root/help/binding_list", 'j'),
        Some(BindingAction::Script(script(1)))
    );
    Ok(())
}

#[test]
fn a_scoped_modal_admits_bindings_scoped_to_its_owner_and_an_open_menu() -> Result<()> {
    let mut map = InputMap::new();
    let owner = "/root/view/reader";
    let inside = "/root/view/reader/inspector/table";
    bind(&mut map, BindingTier::Default, 'j', "", "Unscoped", 1)?;
    bind(
        &mut map,
        BindingTier::Default,
        'k',
        "view",
        "Around the owner",
        2,
    )?;
    bind(
        &mut map,
        BindingTier::Default,
        'v',
        "**/reader/**/",
        "Menu",
        3,
    )?;
    bind(
        &mut map,
        BindingTier::Mode("menu".into()),
        'n',
        "",
        "Menu item",
        4,
    )?;
    bind_framework(
        &mut map,
        HELP,
        InputSpec::Key('n'.into()),
        "**/inspector/**/",
        "Next match",
        command("inspector::next_match"),
    )?;
    map.set_modal_bindings(Some(ModalBindings {
        groups: vec![HELP],
        scoped: true,
        ..ModalBindings::default()
    }));
    map.set_modal_enclosing(Some(Path::from("/root/view")));

    assert_eq!(
        target(&map, inside, 'j'),
        None,
        "an unscoped binding stays out"
    );
    assert_eq!(
        target(&map, inside, 'k'),
        None,
        "a binding scoped to a region around the owner stays out"
    );
    assert_eq!(
        target(&map, inside, 'v'),
        Some(BindingAction::Script(script(3))),
        "a binding scoped to the owner reaches the modal"
    );
    assert_eq!(
        target(&map, owner, 'v'),
        Some(BindingAction::Script(script(3)))
    );
    assert_eq!(
        target(&map, inside, 'n'),
        Some(BindingAction::Command(command("inspector::next_match"))),
        "the modal's group takes its keys"
    );

    assert!(!map.modal_suspends_menus(), "the modal keeps its menus");
    map.open_menu("menu")?;
    assert_eq!(
        target(&map, inside, 'n'),
        Some(BindingAction::Script(script(4))),
        "a menu opened inside the modal takes its keys first"
    );
    map.close_menu();
    map.set_modal_bindings(Some(ModalBindings {
        groups: vec![HELP],
        ..ModalBindings::default()
    }));
    assert!(
        map.modal_suspends_menus(),
        "a framework modal suspends menus"
    );
    Ok(())
}

#[test]
fn a_menu_hides_older_modes_and_the_default_tier() -> Result<()> {
    let mut map = InputMap::new();
    let default = bind(&mut map, BindingTier::Default, 'a', "", "Default", 1)?;
    bind(
        &mut map,
        BindingTier::Mode("normal".to_string()),
        'b',
        "",
        "Normal",
        2,
    )?;
    bind(
        &mut map,
        BindingTier::Mode("prefix".to_string()),
        'c',
        "",
        "Prefix",
        3,
    )?;
    bind(&mut map, BindingTier::Global, '?', "/root/**/", "Help", 4)?;

    map.enter_mode("normal", ModeHolder::Root)?;
    let generation = map.mode_generation();
    map.open_menu("prefix")?;
    assert_ne!(map.mode_generation(), generation);
    assert_eq!(map.menu(), Some("prefix"));
    assert_eq!(map.mode(), Some("prefix"));
    assert_eq!(
        target(&map, "/root/editor", 'c'),
        Some(BindingAction::Script(script(3)))
    );
    assert_eq!(
        target(&map, "/root/editor", '?'),
        Some(BindingAction::Script(script(4))),
        "global bindings still win"
    );
    assert_eq!(target(&map, "/root/editor", 'b'), None);
    assert_eq!(target(&map, "/root/editor", 'a'), None);
    assert_eq!(
        map.registry_status(default, &[Path::from("/root/editor")])
            .label(),
        "blocked by menu prefix"
    );

    map.close_menu();
    assert_eq!(map.menu(), None);
    assert_eq!(
        target(&map, "/root/editor", 'b'),
        Some(BindingAction::Script(script(2)))
    );
    assert_eq!(
        target(&map, "/root/editor", 'a'),
        Some(BindingAction::Script(script(1)))
    );
    Ok(())
}

#[test]
fn application_mutation_cannot_remove_framework_records() -> Result<()> {
    let mut map = InputMap::new();
    let app = bind(&mut map, BindingTier::Default, 'a', "", "App", 1)?;
    let framework = bind_framework(
        &mut map,
        HELP,
        InputSpec::Key('j'.into()),
        "/root/help/**/",
        "Help down",
        command("binding_list::scroll_down"),
    )?;
    assert!(map.unbind(&[app, framework]).is_err());
    assert_eq!(
        map.bindings().len(),
        2,
        "a framework binding in the list keeps the others"
    );
    assert_eq!(
        map.unbind(&[app, app])?,
        [(app, BindingAction::Script(script(1)))]
    );
    assert_eq!(map.unbind(&[app])?, [], "a second removal finds nothing");
    assert!(
        map.unbind_input(
            InputSpec::Key('j'.into()),
            &BindingSelector {
                tier: Some(BindingTier::Framework(HELP)),
                path: None,
            },
        )
        .is_empty()
    );
    map.clear_application();
    assert_eq!(map.bindings().len(), 1);
    assert_eq!(map.bindings()[0].id, framework);
    Ok(())
}

#[test]
fn a_restore_puts_back_the_records_of_every_tier_and_keeps_the_open_modal() -> Result<()> {
    let down = |map: &mut InputMap, key: char| {
        bind_framework(
            map,
            HELP,
            InputSpec::Key(key.into()),
            "/root/help/**/",
            "Help down",
            command("binding_list::scroll_down"),
        )
    };
    let mut map = InputMap::new();
    let framework = down(&mut map, 'j')?;
    let application = bind(&mut map, BindingTier::Default, 'a', "", "Before", 1)?;
    let snapshot = map.snapshot();
    bind(&mut map, BindingTier::Default, 'a', "", "After", 2)?;
    down(&mut map, 'n')?;
    map.set_modal_bindings(Some(ModalBindings {
        groups: vec![HELP],
        ..ModalBindings::default()
    }));
    let generation = map.input_generation();

    map.restore(snapshot);
    let ids = map
        .bindings()
        .iter()
        .map(|record| record.id)
        .collect::<Vec<_>>();
    assert_eq!(ids, [framework, application]);
    assert_eq!(map.bindings()[1].description, "Before");
    assert_eq!(map.active_framework_group(), Some(HELP));
    assert_ne!(map.input_generation(), generation, "observers resync");
    Ok(())
}

#[test]
fn identifier_exhaustion_does_not_replace_an_existing_binding() -> Result<()> {
    let mut map = InputMap::new();
    bind(&mut map, BindingTier::Default, 'a', "", "Existing", 1)?;
    map.next_id = u64::MAX;
    assert!(bind(&mut map, BindingTier::Default, 'a', "", "New", 2).is_err());
    assert_eq!(
        target(&map, "/root", 'a'),
        Some(BindingAction::Script(script(1)))
    );
    Ok(())
}

#[test]
fn replacement_is_scoped_by_input_tier_and_exact_path() -> Result<()> {
    let mut map = InputMap::new();
    let old = bind(&mut map, BindingTier::Default, 'a', "editor/", "Old", 1)?;
    let mode = bind(
        &mut map,
        BindingTier::Mode("insert".to_string()),
        'a',
        "editor/",
        "Mode",
        2,
    )?;
    let new = bind(&mut map, BindingTier::Default, 'a', "editor/", "New", 3)?;

    assert!(map.binding(old).is_none());
    assert!(map.binding(mode).is_some());
    assert!(map.binding(new).is_some());
    assert_eq!(map.bindings().len(), 2);
    assert_eq!(
        target(&map, "/root/editor", 'a'),
        Some(BindingAction::Script(script(3)))
    );
    Ok(())
}

#[test]
fn diagnostics_distinguish_tier_path_insertion_route_and_framework_group_causes() -> Result<()> {
    let mut map = InputMap::new();
    let earlier_route = bind(
        &mut map,
        BindingTier::Default,
        'a',
        "/root/editor/",
        "Earlier route",
        1,
    )?;
    let later_route = bind(
        &mut map,
        BindingTier::Default,
        'a',
        "/root/",
        "Later route",
        2,
    )?;
    let insertion_loser = bind(&mut map, BindingTier::Default, 'b', "*/editor/", "First", 3)?;
    let insertion_winner = bind(&mut map, BindingTier::Default, 'b', "/root/*/", "Second", 4)?;
    let path_loser = bind(&mut map, BindingTier::Default, 'c', "*/", "Loose", 5)?;
    let path_winner = bind(
        &mut map,
        BindingTier::Default,
        'c',
        "editor/",
        "Anchored",
        6,
    )?;
    let default = bind(&mut map, BindingTier::Default, 'd', "", "Default", 7)?;
    let global = bind(&mut map, BindingTier::Global, 'd', "/root/**/", "Global", 8)?;
    let unmatched = bind(&mut map, BindingTier::Default, 'e', "other/", "Other", 9)?;
    let route = [Path::from("/root/editor"), Path::from("/root")];

    assert_eq!(
        map.registry_status(earlier_route, &route).label(),
        "effective"
    );
    assert_eq!(
        map.registry_status(later_route, &route).label(),
        "shadowed at an earlier route node"
    );
    assert_eq!(
        map.registry_status(insertion_loser, &route).label(),
        "shadowed by later insertion"
    );
    assert_eq!(
        map.registry_status(insertion_winner, &route).label(),
        "effective"
    );
    assert_eq!(
        map.registry_status(path_loser, &route).label(),
        "shadowed by a more specific path"
    );
    assert_eq!(
        map.registry_status(path_winner, &route).label(),
        "effective"
    );
    assert_eq!(
        map.registry_status(default, &route).label(),
        "shadowed by a higher-priority tier"
    );
    assert_eq!(map.registry_status(global, &route).label(), "effective");
    assert_eq!(
        map.registry_status(unmatched, &route).label(),
        "path does not match route"
    );

    bind_framework(
        &mut map,
        HELP,
        InputSpec::Key('j'.into()),
        "/root/help/**/",
        "Help down",
        command("binding_list::scroll_down"),
    )?;
    map.set_modal_bindings(Some(ModalBindings {
        groups: vec![HELP],
        ..ModalBindings::default()
    }));
    assert_eq!(
        map.registry_status(earlier_route, &route).label(),
        "blocked by framework group root.help"
    );
    // Global bindings reach through every modal.
    assert_eq!(map.registry_status(global, &route).label(), "effective");
    map.set_modal_bindings(None);
    Ok(())
}

fn options(path: &str, phase: BindingPhase) -> BindingOptions {
    BindingOptions {
        show_in_help: true,
        path: if path.is_empty() {
            None
        } else {
            Some(path.parse().expect("valid path filter"))
        },
        tier: BindingTier::Default,
        description: "Test action".to_string(),
        source: None,
        phase: Some(phase),
    }
}

#[test]
fn explicit_phase_is_independent_of_selector() -> Result<()> {
    let mut map = InputMap::new();
    let input = InputSpec::Key('x'.into());
    for path in ["editor", "editor/"] {
        for phase in [BindingPhase::BeforeWidget, BindingPhase::AfterWidget] {
            map.clear_application();
            let (id, _) = map.bind(
                input,
                options(path, phase),
                BindingAction::Script(script(1)),
            )?;
            assert_eq!(map.binding(id).unwrap().phase, phase);
            let resolved = map
                .resolve_match(&Path::from("/root/editor"), input)
                .unwrap();
            assert_eq!(resolved.phase, phase);
        }
    }
    Ok(())
}

#[test]
fn omitted_phase_is_after_widget() -> Result<()> {
    let mut map = InputMap::new();
    for (path, route) in [
        ("editor", "/root/editor"),
        ("editor", "/root/editor/child"),
        ("editor/", "/root/editor"),
        ("", "/root/editor"),
    ] {
        map.clear_application();
        bind(
            &mut map,
            BindingTier::Default,
            'x',
            path,
            "Default phase",
            1,
        )?;
        let resolved = map
            .resolve_match(&Path::from(route), InputSpec::Key('x'.into()))
            .unwrap();
        assert_eq!(resolved.phase, BindingPhase::AfterWidget);
    }
    Ok(())
}

#[test]
fn a_mouse_binding_takes_either_phase() -> Result<()> {
    let mut map = InputMap::new();
    let input = InputSpec::Mouse(Mouse::parse_spec("ScrollUp").unwrap());
    for phase in [BindingPhase::BeforeWidget, BindingPhase::AfterWidget] {
        map.clear_application();
        map.bind(
            input,
            options("editor/", phase),
            BindingAction::Script(script(1)),
        )?;
        let resolved = map
            .resolve_match(&Path::from("/root/editor"), input)
            .unwrap();
        assert_eq!(resolved.phase, phase);
    }

    // A framework group takes the early phase on the same terms.
    let mut options = options("/root/dialog/**/", BindingPhase::BeforeWidget);
    options.tier = BindingTier::Framework(HELP);
    let id = framework(
        &mut map,
        Mouse::parse_spec("LeftDown").unwrap(),
        options,
        command("button::activate"),
    )?;
    assert_eq!(
        map.binding(id).unwrap().phase,
        BindingPhase::BeforeWidget,
        "a framework mouse binding keeps the phase it declared"
    );
    Ok(())
}

#[test]
fn a_global_binding_without_a_path_matches_every_route() -> Result<()> {
    let mut map = InputMap::new();
    let global = |path: Option<&str>| -> Result<BindingOptions> {
        Ok(BindingOptions {
            path: path.map(str::parse).transpose()?,
            ..BindingOptions::new(BindingTier::Global, "Global")
        })
    };
    let action = BindingAction::Script(script(1));
    let (id, _) = map.bind('x'.into(), global(None)?, action.clone())?;
    assert_eq!(map.bindings()[0].path_filter(), "/**/");
    for route in ["/root", "/other_app/pane/editor"] {
        assert_eq!(target(&map, route, 'x'), Some(action.clone()), "{route}");
    }

    let (_, removed) = map.bind('x'.into(), global(Some("/**/"))?, action.clone())?;
    assert_eq!(removed, [(id, action.clone())], "the path is the default");
    for path in ["", "pane", "/pane", "pane/"] {
        assert!(
            map.bind('x'.into(), global(Some(path))?, action.clone())
                .is_err(),
            "a given path {path:?} must be anchored at both ends"
        );
    }
    Ok(())
}

#[test]
fn a_selector_without_a_tier_matches_the_bindings_outside_every_mode() -> Result<()> {
    let mut map = InputMap::new();
    let mode = || BindingTier::Mode("menu".to_string());
    for (tier, path) in [
        (BindingTier::Global, "/**/"),
        (BindingTier::Default, ""),
        (BindingTier::Default, "pane/"),
        (mode(), ""),
        (mode(), "pane/"),
    ] {
        bind(&mut map, tier, 'd', path, "Bound", 1)?;
    }
    bind(&mut map, BindingTier::Default, 'e', "", "Other key", 1)?;
    let selected = |tier: Option<BindingTier>, path: Option<&str>| {
        let selector = BindingSelector {
            tier,
            path: path.map(str::to_string),
        };
        map.clone()
            .unbind_input('d'.into(), &selector)
            .into_iter()
            .map(|(id, _)| {
                let record = map.binding(id).expect("the binding was installed");
                (record.tier.label(), record.path_filter())
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        selected(None, None),
        [("global", "/**/"), ("default", ""), ("default", "pane/")]
    );
    assert_eq!(selected(None, Some("pane/")), [("default", "pane/")]);
    assert_eq!(
        selected(None, Some("")),
        [("default", "")],
        "an empty path is the text of a binding without one"
    );
    assert_eq!(
        selected(Some(BindingTier::Default), None),
        [("default", ""), ("default", "pane/")]
    );
    assert_eq!(
        selected(Some(mode()), None),
        [("mode", ""), ("mode", "pane/")]
    );
    assert_eq!(selected(Some(mode()), Some("other/")), []);
    Ok(())
}

#[test]
fn application_command_targets_replace_and_remove_like_callbacks() -> Result<()> {
    let mut map = InputMap::new();
    let script_id = bind(&mut map, BindingTier::Default, 'x', "", "Script", 1)?;
    let action = BindingAction::Command(command("editor::undo").with_target(CommandTarget::Focus));
    let (command_id, removed) = map.bind(
        InputSpec::Key('x'.into()),
        options("", BindingPhase::AfterWidget),
        action.clone(),
    )?;
    assert_eq!(removed, [(script_id, BindingAction::Script(script(1)))]);
    assert_eq!(target(&map, "/root", 'x'), Some(action.clone()));
    assert_eq!(map.unbind(&[command_id])?, [(command_id, action.clone())]);
    assert_eq!(map.unbind(&[command_id])?, []);

    let (command_id, _) = map.bind(
        InputSpec::Key('x'.into()),
        options("", BindingPhase::AfterWidget),
        action.clone(),
    )?;
    let (_, removed) = map.bind(
        InputSpec::Key('x'.into()),
        options("", BindingPhase::AfterWidget),
        BindingAction::Script(script(2)),
    )?;
    assert_eq!(removed, [(command_id, action)]);
    Ok(())
}

#[test]
fn application_snapshot_and_clear_include_commands() -> Result<()> {
    let mut map = InputMap::new();
    let action = BindingAction::Command(
        command("editor::undo").with_target(CommandTarget::Exact(testing_node_id())),
    );
    let (command_id, _) = map.bind(
        InputSpec::Key('x'.into()),
        options("", BindingPhase::BeforeWidget),
        action.clone(),
    )?;
    let snapshot = map.snapshot();
    let script_id = bind(&mut map, BindingTier::Default, 'y', "", "Script", 1)?;
    assert_eq!(map.callbacks().collect::<Vec<_>>(), [script(1)]);
    let removed = map.clear_application();
    assert_eq!(
        removed,
        [
            (command_id, action.clone()),
            (script_id, BindingAction::Script(script(1)))
        ]
    );
    assert!(map.bindings().is_empty());
    map.restore(snapshot);
    assert_eq!(map.bindings().len(), 1);
    assert_eq!(target(&map, "/root", 'x'), Some(action));
    assert_eq!(
        map.binding(command_id).unwrap().phase,
        BindingPhase::BeforeWidget
    );
    Ok(())
}

#[test]
fn framework_binding_options_preserve_explicit_phase() -> Result<()> {
    let mut map = InputMap::new();
    let mut options = options("/root/help/**/", BindingPhase::AfterWidget);
    options.tier = BindingTier::Framework(HELP);
    let input = InputSpec::Key('j'.into());
    let action = command("binding_list::scroll_down").with_target(CommandTarget::Focus);
    let id = framework(&mut map, input, options.clone(), action.clone())?;
    assert_eq!(
        framework(&mut map, input, options.clone(), action.clone())?,
        id
    );
    map.set_modal_bindings(Some(ModalBindings {
        groups: vec![HELP],
        ..ModalBindings::default()
    }));
    let resolved = map
        .resolve_match(&Path::from("/root/help/list"), input)
        .unwrap();
    assert_eq!(resolved.phase, BindingPhase::AfterWidget);
    assert_eq!(resolved.action, BindingAction::Command(action.clone()));
    options.phase = Some(BindingPhase::BeforeWidget);
    assert!(framework(&mut map, input, options, action).is_err());
    assert_eq!(map.binding(id).unwrap().phase, BindingPhase::AfterWidget);
    Ok(())
}

/// An intent that the tests register.
const CLEAR: IntentName = IntentName::new("test.clear");

/// A second intent of the tests.
const REVERT: IntentName = IntentName::new("test.revert");

fn register_action(map: &mut InputMap, name: IntentName) -> Result<()> {
    map.register_intent(IntentSpec::new(name, "Test action")?)
}

fn bind_action(
    map: &mut InputMap,
    tier: BindingTier,
    key: impl Into<Key>,
    path: &str,
    name: IntentName,
    description: &str,
) -> Result<BindingId> {
    map.bind(
        InputSpec::Key(key.into()),
        BindingOptions {
            show_in_help: true,
            tier,
            path: if path.is_empty() {
                None
            } else {
                Some(path.parse()?)
            },
            description: description.to_string(),
            source: None,
            phase: None,
        },
        BindingAction::Intent(name.into()),
    )
    .map(|(id, _)| id)
}

#[test]
fn an_intent_name_panics_when_it_is_malformed() {
    for name in ["", "clear", ".clear", "test.", "a..b", "test.a b", "test.é"] {
        assert!(
            catch_unwind(|| IntentName::new(name)).is_err(),
            "{name:?} is malformed"
        );
    }
    assert_eq!(IntentName::new("test.a-b.c").as_str(), "test.a-b.c");
}

#[test]
fn the_catalog_registers_each_name_once() -> Result<()> {
    let mut map = InputMap::new();
    register_action(&mut map, CLEAR)?;
    register_action(&mut map, CLEAR)?;
    assert!(
        map.register_intent(IntentSpec::new(CLEAR, "Other")?)
            .is_err(),
        "a conflicting description is rejected"
    );
    assert_eq!(
        map.intents().resolve("test.clear"),
        Some(Intent::Named(CLEAR))
    );
    assert_eq!(map.intents().resolve("test.revert"), None);

    // The navigation intents belong to the runtime. A name that spells one
    // is refused, also with the same description, and binds nothing.
    for nav in NavIntent::ALL {
        assert_eq!(map.intents().resolve(nav.name()), Some(Intent::Nav(nav)));
        let name = IntentName::new(nav.name());
        let (_, description) = map
            .intents()
            .iter()
            .find(|(registered, _)| *registered == nav.name())
            .expect("the catalog holds every navigation intent");
        let same = IntentSpec::new(name, description)?;
        assert!(map.register_intent(same).is_err(), "{name} is built in");
        assert!(
            bind_action(&mut map, BindingTier::Default, 'x', "", name, "Imposter").is_err(),
            "{name} does not name the navigation intent"
        );
    }
    Ok(())
}

#[test]
fn intents_validate_registration_phases_and_inputs() -> Result<()> {
    let mut map = InputMap::new();
    register_action(&mut map, CLEAR)?;

    let options = BindingOptions {
        show_in_help: true,
        tier: BindingTier::Default,
        path: None,
        description: "Clear".to_string(),
        source: None,
        phase: None,
    };
    assert!(
        map.bind(
            InputSpec::Key('x'.into()),
            options.clone(),
            BindingAction::Intent(REVERT.into()),
        )
        .is_err(),
        "an unregistered intent name is rejected"
    );
    let mut late = options.clone();
    late.phase = Some(BindingPhase::AfterWidget);
    assert!(
        map.bind(
            InputSpec::Key('x'.into()),
            late,
            BindingAction::Intent(CLEAR.into()),
        )
        .is_err(),
        "an action cannot run after the widget"
    );
    let mut early = options.clone();
    early.phase = Some(BindingPhase::BeforeWidget);
    let (id, _) = map.bind(
        InputSpec::Key('x'.into()),
        early,
        BindingAction::Intent(CLEAR.into()),
    )?;
    assert_eq!(
        map.binding(id).map(|record| record.phase),
        Some(BindingPhase::BeforeWidget),
        "an explicit before_widget matches the phase every action takes"
    );
    map.unbind(&[id])?;
    let (id, _) = map.bind(
        InputSpec::Key('x'.into()),
        options.clone(),
        BindingAction::Intent(CLEAR.into()),
    )?;
    assert_eq!(
        map.binding(id).map(|record| record.phase),
        Some(BindingPhase::BeforeWidget),
        "an omitted phase stores an action as before_widget"
    );
    map.unbind(&[id])?;
    assert!(
        map.bind(
            InputSpec::Mouse(Mouse::parse_spec("LeftDown")?),
            options,
            BindingAction::Intent(CLEAR.into()),
        )
        .is_err(),
        "an action accepts keys only"
    );
    Ok(())
}

#[test]
fn a_framework_action_modal_admits_only_allowlisted_actions() -> Result<()> {
    let mut map = InputMap::new();
    register_action(&mut map, CLEAR)?;
    register_action(&mut map, REVERT)?;
    bind_action(&mut map, BindingTier::Default, 'x', "", CLEAR, "Allowed")?;
    bind_action(&mut map, BindingTier::Default, 'y', "", REVERT, "Other")?;
    bind(&mut map, BindingTier::Default, 'z', "", "Callback", 1)?;
    map.set_modal_bindings(Some(ModalBindings {
        groups: vec![HELP],
        intents: vec![Intent::Named(CLEAR)],
        ..ModalBindings::default()
    }));
    let path = Path::from("/root/help/list");
    let allowed = map.resolve_match(&path, InputSpec::Key('x'.into()));
    assert_eq!(
        allowed.map(|resolved| resolved.description.as_str()),
        Some("Allowed")
    );
    assert!(
        map.resolve_match(&path, InputSpec::Key('y'.into()))
            .is_none(),
        "an action outside the allowlist is not admitted"
    );
    assert!(
        map.resolve_match(&path, InputSpec::Key('z'.into()))
            .is_none(),
        "an application callback is not admitted"
    );
    assert!(map.candidate_keys().contains(&Key::from('x')));

    map.set_modal_bindings(Some(ModalBindings {
        groups: vec![HELP],
        ..ModalBindings::default()
    }));
    assert!(
        map.resolve_match(&path, InputSpec::Key('x'.into()))
            .is_none(),
        "a framework-only modal excludes application actions"
    );
    assert!(!map.candidate_keys().contains(&Key::from('x')));
    Ok(())
}

#[test]
fn a_scoped_modal_also_admits_its_listed_intents() -> Result<()> {
    let mut map = InputMap::new();
    register_action(&mut map, CLEAR)?;
    register_action(&mut map, REVERT)?;
    let listed = bind_action(&mut map, BindingTier::Default, 'x', "", CLEAR, "Listed")?;
    bind_action(&mut map, BindingTier::Default, 'y', "", REVERT, "Other")?;
    map.set_modal_bindings(Some(ModalBindings {
        intents: vec![Intent::Named(CLEAR)],
        scoped: true,
        ..ModalBindings::default()
    }));
    let path = Path::from("/root/help/list");
    let winner = |key: char| {
        map.resolve_match(&path, InputSpec::Key(key.into()))
            .map(|resolved| resolved.id)
    };
    assert_eq!(winner('x'), Some(listed), "a listed intent needs no path");
    assert_eq!(
        winner('y'),
        None,
        "another binding without a path stays out"
    );
    Ok(())
}

#[test]
fn a_modal_without_a_group_names_itself_as_the_cause() -> Result<()> {
    let mut map = InputMap::new();
    let default = bind(&mut map, BindingTier::Default, 'a', "", "Default", 1)?;
    let global = bind(&mut map, BindingTier::Global, 'g', "/root/**/", "Global", 2)?;
    let route = [Path::from("/root/help/list")];
    map.open_menu("prefix")?;
    map.set_modal_bindings(Some(ModalBindings::default()));
    assert_eq!(
        map.registry_status(default, &route).label(),
        "blocked by the open modal",
        "the modal suspends the menu, so the menu is not the cause"
    );
    assert_eq!(map.registry_status(global, &route).label(), "effective");
    Ok(())
}

#[test]
fn regression_a_scoped_modal_names_the_mode_or_the_menu_as_the_cause() -> Result<()> {
    let mut map = InputMap::new();
    let path = "**/list/**/";
    let default = bind(&mut map, BindingTier::Default, 'a', path, "Default", 1)?;
    let inactive = bind(
        &mut map,
        BindingTier::Mode("insert".into()),
        'b',
        path,
        "Insert",
        2,
    )?;
    let route = [Path::from("/root/help/list")];
    for groups in [vec![], vec![HELP]] {
        map.set_modal_bindings(Some(ModalBindings {
            groups,
            scoped: true,
            ..ModalBindings::default()
        }));
        assert_eq!(map.registry_status(default, &route).label(), "effective");
        assert_eq!(
            map.registry_status(inactive, &route).label(),
            "inactive mode insert"
        );
        map.open_menu("prefix")?;
        assert_eq!(
            map.registry_status(default, &route).label(),
            "blocked by menu prefix",
            "a scoped modal keeps the menu, which takes the next key"
        );
        map.close_menu();
    }
    Ok(())
}

#[test]
fn a_framework_modal_suspends_the_menu_cutoff() -> Result<()> {
    let mut map = InputMap::new();
    register_action(&mut map, CLEAR)?;
    let allowed = bind_action(&mut map, BindingTier::Default, 'x', "", CLEAR, "Allowed")?;
    map.open_menu("prefix")?;
    map.set_modal_bindings(Some(ModalBindings {
        groups: vec![HELP],
        intents: vec![Intent::Named(CLEAR)],
        ..ModalBindings::default()
    }));
    let route = [Path::from("/root/help/list")];
    assert_eq!(
        map.resolve_match(&route[0], InputSpec::Key('x'.into()))
            .map(|resolved| resolved.id),
        Some(allowed),
        "a suspended menu leaves the default tier reachable"
    );
    assert_eq!(
        map.registry_status(allowed, &route),
        RegistryStatus::Effective
    );

    map.set_modal_bindings(None);
    assert!(
        map.resolve_match(&route[0], InputSpec::Key('x'.into()))
            .is_none(),
        "without the modal, the menu cuts off the default tier"
    );
    Ok(())
}

#[test]
fn a_mode_is_active_while_a_holder_is_on_the_focus_path() -> Result<()> {
    let mut arena = NodeArena::new();
    let (a, b) = (arena.insert(()), arena.insert(()));
    let mut map = InputMap::new();
    map.sync_mode_holders(vec![a], |_| true);
    map.enter_mode("voice", ModeHolder::Node(a))?;
    map.enter_mode("voice", ModeHolder::Node(b))?;
    assert_eq!(map.active_modes(), vec!["voice"]);

    map.leave_mode("voice", ModeHolder::Node(b))?;
    assert_eq!(
        map.active_modes(),
        vec!["voice"],
        "one holder's leave keeps the other's hold"
    );
    map.sync_mode_holders(vec![b], |_| true);
    assert!(
        map.active_modes().is_empty(),
        "a holder off the focus path makes no mode active"
    );
    assert!(
        map.menu_stack("voice").is_none(),
        "a held mode names no menu, live or not"
    );
    map.sync_mode_holders(vec![a], |_| true);
    assert_eq!(
        map.active_modes(),
        vec!["voice"],
        "the hold comes back with the focus"
    );

    map.enter_mode("global", ModeHolder::Root)?;
    map.sync_mode_holders(Vec::new(), |node| node != a);
    assert_eq!(
        map.active_modes(),
        vec!["global"],
        "the root holds everywhere, and a removed node holds nothing"
    );
    map.sync_mode_holders(vec![a], |_| true);
    assert_eq!(
        map.active_modes(),
        vec!["global"],
        "a removed node's hold does not come back"
    );
    Ok(())
}

#[test]
fn named_modes_enter_move_and_leave_by_name() -> Result<()> {
    let mut map = InputMap::new();
    map.enter_mode("normal", ModeHolder::Root)?;
    map.enter_mode("insert", ModeHolder::Root)?;
    assert_eq!(map.active_modes(), vec!["insert", "normal"]);

    let generation = map.mode_generation();
    map.enter_mode("insert", ModeHolder::Root)?;
    assert_eq!(
        map.mode_generation(),
        generation,
        "entering the newest mode changes nothing"
    );
    map.enter_mode("normal", ModeHolder::Root)?;
    assert_eq!(
        map.active_modes(),
        vec!["normal", "insert"],
        "an active mode moves to the top, and one name appears once"
    );

    map.leave_mode("insert", ModeHolder::Root)?;
    assert_eq!(
        map.active_modes(),
        vec!["normal"],
        "a mode leaves from any position"
    );
    let generation = map.mode_generation();
    map.leave_mode("insert", ModeHolder::Root)?;
    assert!(
        map.enter_mode("", ModeHolder::Root).is_err(),
        "the default mode has no name to enter"
    );
    assert!(
        map.leave_mode("", ModeHolder::Root).is_err(),
        "the default mode has no name to leave"
    );
    assert_eq!(
        map.mode_generation(),
        generation,
        "a no-op or a failed call leaves the hooks alone"
    );
    assert_eq!(map.active_modes(), vec!["normal"]);
    Ok(())
}

#[test]
fn a_mode_enters_under_a_menu_that_a_framework_modal_suspends() -> Result<()> {
    let mut map = InputMap::new();
    map.open_menu("go")?;
    map.set_modal_bindings(Some(ModalBindings {
        groups: vec![HELP],
        ..ModalBindings::default()
    }));
    assert!(map.modal_suspends_menus());
    map.enter_mode("insert", ModeHolder::Root)?;
    map.set_modal_bindings(None);
    assert_eq!(map.active_modes(), vec!["go", "insert"]);
    assert_eq!(map.menu(), Some("go"), "the menu still waits");
    let snapshot = map.snapshot();
    map.clear_application();
    assert!(map.active_modes().is_empty());
    map.restore(snapshot);
    assert_eq!(map.active_modes(), vec!["go", "insert"]);
    assert_eq!(map.mode(), Some("go"), "a restore keeps the menu newest");
    Ok(())
}

#[test]
fn a_waiting_menu_stays_the_newest_mode() -> Result<()> {
    let mut map = InputMap::new();
    map.enter_mode("normal", ModeHolder::Root)?;
    map.open_menu("go")?;
    let generation = map.mode_generation();
    assert!(
        map.enter_mode("go", ModeHolder::Root).is_err(),
        "one name never names a mode and a menu at once"
    );
    assert!(
        map.enter_mode("", ModeHolder::Root).is_err(),
        "a mode must have a name"
    );
    assert!(
        map.leave_mode("go", ModeHolder::Root).is_err(),
        "the menu closes with its key"
    );
    assert_eq!(map.active_modes(), vec!["go", "normal"]);
    assert_eq!(
        map.mode_generation(),
        generation,
        "the failed calls change nothing"
    );

    map.enter_mode("insert", ModeHolder::Root)?;
    assert_eq!(
        map.active_modes(),
        vec!["go", "insert", "normal"],
        "a mode enters under the waiting menu"
    );
    assert_eq!(map.menu(), Some("go"));
    assert_eq!(map.mode(), Some("go"));
    map.leave_mode("normal", ModeHolder::Root)?;
    assert_eq!(
        map.active_modes(),
        vec!["go", "insert"],
        "other modes can leave while a menu waits"
    );
    map.close_menu();
    assert_eq!(map.active_modes(), vec!["insert"]);
    assert_eq!(
        map.mode(),
        Some("insert"),
        "the mode is active once the menu closes"
    );
    map.leave_mode("insert", ModeHolder::Root)?;
    assert!(map.open_menu("").is_err(), "a menu must name its mode");
    map.enter_mode("go", ModeHolder::Root)?;
    assert!(
        map.open_menu("go").is_err(),
        "one name never names a mode and a menu at once"
    );
    assert_eq!(map.active_modes(), vec!["go"]);
    Ok(())
}

/// One event on the mode stack.
#[derive(Clone, Debug)]
enum ModeOp {
    /// Enter a mode.
    Enter(&'static str),
    /// Leave a mode.
    Leave(&'static str),
    /// Open a menu.
    Open(&'static str),
    /// Close the waiting menu.
    Close,
    /// Clear the application modes.
    Clear,
    /// Capture the application state.
    Snapshot,
    /// Restore the last captured state.
    Restore,
}

/// Reference model of the mode stack: entries in push order, each with
/// whether it is the menu.
#[derive(Clone, Debug, Default)]
struct ModeModel(Vec<(&'static str, bool)>);

impl ModeModel {
    /// Return the waiting menu.
    fn menu(&self) -> Option<&'static str> {
        self.0
            .last()
            .filter(|(_, menu)| *menu)
            .map(|(name, _)| *name)
    }

    /// Apply `op`, returning whether it succeeded.
    fn apply(&mut self, op: &ModeOp, saved: &mut Option<Self>) -> bool {
        let admitted = match *op {
            ModeOp::Enter(name) => !name.is_empty() && self.menu() != Some(name),
            ModeOp::Leave(name) => !name.is_empty() && self.menu() != Some(name),
            ModeOp::Open(name) => {
                !name.is_empty()
                    && self.menu().is_none()
                    && !self.0.iter().any(|(active, _)| *active == name)
            }
            ModeOp::Close | ModeOp::Clear | ModeOp::Snapshot | ModeOp::Restore => true,
        };
        if !admitted {
            return false;
        }
        match *op {
            ModeOp::Enter(name) => {
                self.0.retain(|(active, _)| *active != name);
                // A mode enters under a waiting menu, which stays newest.
                let below_menu = self.0.len() - usize::from(self.menu().is_some());
                self.0.insert(below_menu, (name, false));
            }
            ModeOp::Leave(name) => self.0.retain(|(active, _)| *active != name),
            ModeOp::Open(name) => self.0.push((name, true)),
            ModeOp::Close => {
                if self.menu().is_some() {
                    self.0.pop();
                }
            }
            ModeOp::Clear => self.0.clear(),
            ModeOp::Snapshot => *saved = Some(self.clone()),
            ModeOp::Restore => {
                if let Some(saved) = saved {
                    *self = saved.clone();
                }
            }
        }
        true
    }

    /// Return the modes in resolution order.
    fn reported(&self) -> Vec<&'static str> {
        self.0.iter().rev().map(|(name, _)| *name).collect()
    }
}

/// Generate one mode stack event over a few names.
fn mode_op() -> impl Strategy<Value = ModeOp> {
    let name = prop::sample::select(vec!["", "a", "b", "c"]);
    prop_oneof![
        name.clone().prop_map(ModeOp::Enter),
        name.clone().prop_map(ModeOp::Leave),
        name.prop_map(ModeOp::Open),
        Just(ModeOp::Close),
        Just(ModeOp::Clear),
        Just(ModeOp::Snapshot),
        Just(ModeOp::Restore),
    ]
}

proptest! {
    #[test]
    fn the_mode_stack_reports_modes_in_order_with_the_menu_newest(
        ops in collection::vec(mode_op(), 0..40)
    ) {
        let mut map = InputMap::new();
        let mut model = ModeModel::default();
        let mut saved_map = None;
        let mut saved_model = None;
        for op in &ops {
            let ok = match *op {
                ModeOp::Enter(name) => map.enter_mode(name, ModeHolder::Root).is_ok(),
                ModeOp::Leave(name) => map.leave_mode(name, ModeHolder::Root).is_ok(),
                ModeOp::Open(name) => map.open_menu(name).is_ok(),
                ModeOp::Close => {
                    map.close_menu();
                    true
                }
                ModeOp::Clear => {
                    map.clear_application();
                    true
                }
                ModeOp::Snapshot => {
                    saved_map = Some(map.snapshot());
                    true
                }
                ModeOp::Restore => {
                    if let Some(saved) = &saved_map {
                        map.restore(saved.clone());
                    }
                    true
                }
            };
            prop_assert_eq!(ok, model.apply(op, &mut saved_model), "{:?}", op);
            prop_assert_eq!(map.active_modes(), model.reported());
            prop_assert_eq!(map.menu(), model.menu());
            let newest = model.reported().first().copied();
            prop_assert_eq!(map.mode(), newest);
        }
    }
}
