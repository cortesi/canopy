use canopy::{
    Context, Register, TypedId, Widget,
    commands::ScriptEnum,
    error::Result,
    geom::{Point, PointI32, Size},
    input::{key, key::KeyCode, mouse},
    layout::FrameMode,
    style::{
        Attr, AttrSet, PartialStyle, ResolvedStyle,
        themes::{self, Theme},
    },
    testing::harness::Harness,
};
use canopy_widgets::{Dropdown, Selector, Tabs};

use super::{Mount, root_harness};
use crate::style::{EffectOption, Stylegym, ThemeOption, binding_setup};

/// Index of the rules tab.
const RULES: usize = 1;
/// Index of the widgets tab.
const WIDGETS: usize = 2;
/// Index of the syntax tab.
const SYNTAX: usize = 3;
/// Index of the text samples tab.
const TEXT: usize = 4;

fn setup_harness(size: Size) -> Result<Harness> {
    root_harness(
        Stylegym::new(),
        |builder| binding_setup(builder.configure(Stylegym::register)),
        size,
        Mount::Replace,
    )
}

/// Use box characters for tests that locate a frame by its corners or sides.
fn glyph_harness(size: Size) -> Result<Harness> {
    let mut harness = setup_harness(size)?;
    harness.canopy.set_frame_mode(FrameMode::Glyphs);
    harness.render()?;
    Ok(harness)
}

fn show_tab(harness: &mut Harness, index: usize) -> Result<()> {
    harness
        .with_root_widget_context(|stylegym: &mut Stylegym, ctx| stylegym.show_tab(ctx, index))?;
    harness.render()
}

/// Assert that `text` is on screen, printing the screen when it is not.
fn assert_on_screen(harness: &Harness, text: &str) {
    assert!(
        harness.tbuf().contains_text(text),
        "{text:?} is not on screen:\n{}",
        harness.screen()
    );
}

/// Assert that `text` is not on screen, printing the screen when it is.
fn assert_off_screen(harness: &Harness, text: &str) {
    assert!(
        !harness.tbuf().contains_text(text),
        "{text:?} is on screen:\n{}",
        harness.screen()
    );
}

/// Send `steps` downward wheel steps at a screen location, then render.
fn wheel_down(harness: &mut Harness, at: Point, steps: usize) -> Result<()> {
    for _ in 0..steps {
        harness.mouse(mouse::MouseEvent {
            offset: None,
            action: mouse::Action::ScrollDown,
            button: mouse::Button::None,
            modifiers: key::Empty,
            location: PointI32::try_from(at)?,
        })?;
    }
    harness.render()
}

/// Return how many rows show a thumb glyph in screen column `x`.
fn thumb_rows(harness: &Harness, x: usize) -> usize {
    harness
        .tbuf()
        .lines()
        .iter()
        .filter(|line| line.chars().nth(x) == Some('█'))
        .count()
}

#[test]
fn installed_stylegym_keeps_controls_beside_styles() -> Result<()> {
    let harness = root_harness(
        Stylegym::new(),
        |builder| binding_setup(builder.configure(Stylegym::register)),
        Size::new(80, 24),
        Mount::Wrap,
    )?;
    let app = harness
        .canopy
        .with_root_view(|context| context.unique_descendant::<Stylegym>(context.root_id()))?
        .expect("stylegym node");

    harness.canopy.with_root_view(|context| {
        let children = context.children_of(app);
        let [controls, styles] = children.as_slice() else {
            panic!("stylegym must have controls and styles children");
        };
        let controls = context.view_of(*controls).expect("controls view").outer;
        let styles = context.view_of(*styles).expect("styles view").outer;

        assert_eq!(controls.top(), styles.top());
        assert_eq!(controls.h, styles.h);
        assert_eq!(controls.right(), styles.left());
    });

    Ok(())
}

#[test]
fn tab_keys_switch_the_visible_page() -> Result<()> {
    let mut harness = setup_harness(Size::new(120, 40))?;
    assert_on_screen(&harness, "Surfaces");

    harness.key('l')?;
    harness.render()?;
    assert_on_screen(&harness, "Rules in the active theme");
    assert_off_screen(&harness, "Surfaces");

    harness.key('h')?;
    harness.render()?;
    assert_on_screen(&harness, "Surfaces");

    harness.key(KeyCode::Right)?;
    harness.render()?;
    assert_on_screen(&harness, "Rules in the active theme");

    harness.key(KeyCode::Left)?;
    harness.render()?;
    assert_on_screen(&harness, "Surfaces");

    show_tab(&mut harness, WIDGETS)?;
    assert_on_screen(&harness, "Pressed");
    assert_on_screen(&harness, "Focus me and type");

    show_tab(&mut harness, SYNTAX)?;
    assert_on_screen(&harness, "impl Point");
    assert_on_screen(&harness, "function setup()");
    Ok(())
}

/// Press `key` `times` times, rendering after each press.
fn press(harness: &mut Harness, key: char, times: usize) -> Result<()> {
    for _ in 0..times {
        harness.key(key)?;
        harness.render()?;
    }
    Ok(())
}

#[test]
fn scroll_keys_follow_the_active_page() -> Result<()> {
    let mut harness = root_harness(
        Stylegym::new(),
        |builder| binding_setup(builder.configure(Stylegym::register)),
        Size::new(80, 12),
        Mount::Wrap,
    )?;
    assert_on_screen(&harness, "Surfaces");
    press(&mut harness, 'j', 4)?;
    assert_off_screen(&harness, "Surfaces");

    press(&mut harness, 'l', 1)?;
    assert_on_screen(&harness, "Rules in the active theme");
    press(&mut harness, 'j', 2)?;
    assert_off_screen(&harness, "Rules in the active theme");

    // Back through the palette and around to the text page, then forward. A
    // page comes back where it was left.
    press(&mut harness, 'h', 2)?;
    assert_on_screen(&harness, "Color Palette");
    press(&mut harness, 'j', 3)?;
    assert_off_screen(&harness, "Color Palette");
    press(&mut harness, 'l', 1)?;
    assert_off_screen(&harness, "Surfaces");
    press(&mut harness, 'k', 4)?;
    assert_on_screen(&harness, "Surfaces");
    Ok(())
}

#[test]
fn palette_and_rules_follow_the_selected_theme() -> Result<()> {
    let mut harness = setup_harness(Size::new(120, 40))?;
    // The default theme's accent and Solarized's blue.
    let accent = themes::default_dark().accent.to_hex();
    let blue = "#268bd2";
    assert_on_screen(&harness, &accent);
    assert_off_screen(&harness, blue);

    harness.with_unique(|dropdown: &mut Dropdown<ThemeOption>, ctx| {
        dropdown.choose(ctx, Theme::SolarizedDark.index())
    })?;
    harness.render()?;
    assert_on_screen(&harness, blue);
    assert_off_screen(&harness, &accent);

    show_tab(&mut harness, RULES)?;
    assert_on_screen(&harness, "/button/focused/face");
    assert_on_screen(&harness, blue);
    Ok(())
}

/// Focus the only widget of type `W`, and return its node.
fn focus_unique<W: Widget + 'static>(ctx: &mut dyn Context) -> Result<TypedId<W>> {
    let node = ctx
        .unique_descendant::<W>(ctx.node_id())?
        .expect("the widget is mounted");
    ctx.set_focus(node)?;
    Ok(node)
}

#[test]
fn the_theme_dropdown_applies_the_theme_that_the_user_chooses() -> Result<()> {
    let mut harness = root_harness(
        Stylegym::new(),
        |builder| binding_setup(builder.configure(Stylegym::register)),
        Size::new(80, 24),
        Mount::Wrap,
    )?;
    let effects = harness.locate("Effects").expect("the effects");
    let blue = "#268bd2";
    assert_off_screen(&harness, blue);

    harness.click_text("default dark ▼")?;
    assert_on_screen(&harness, "✓ default dark");
    press(&mut harness, 'j', Theme::SolarizedDark.index())?;
    harness.key(key::KeyCode::Enter)?;
    assert_on_screen(&harness, "solarized dark ▼");
    assert_off_screen(&harness, "✓");
    assert_on_screen(&harness, blue);
    assert_eq!(harness.locate("Effects"), Some(effects), "nothing moves");

    // The press gave the dropdown the keys.
    harness.key(' ')?;
    harness.click_text("dracula")?;
    assert_on_screen(&harness, "dracula ▼");
    assert_off_screen(&harness, blue);
    assert_eq!(harness.canopy.notices(), []);
    Ok(())
}

#[test]
fn scripts_do_not_list_the_actions_of_the_button_samples() -> Result<()> {
    let mut harness = setup_harness(Size::new(120, 40))?;
    harness.script(
        r#"
        local seen: { [string]: boolean } = {}
        for _, info in canopy.commands() do
            if info.owner == "stylegym" then
                seen[info.name] = true
            end
        end
        canopy.assert(seen.show_modal, "the gym lists its own commands")
        for _, name in { "sample", "unavailable" } do
            canopy.assert(not seen[name], name)
        end
        "#,
    )
}

#[test]
fn enter_chooses_in_the_sample_selector_and_the_effects_selector() -> Result<()> {
    let mut harness = setup_harness(Size::new(120, 40))?;
    show_tab(&mut harness, WIDGETS)?;

    let sample = harness
        .with_root_widget_context(|_: &mut Stylegym, ctx| focus_unique::<Selector<String>>(ctx))?;
    press(&mut harness, 'j', 1)?;
    harness.key(key::KeyCode::Enter)?;
    harness.with_widget(sample, |selector: &mut Selector<String>| {
        assert_eq!(selector.chosen().map(String::as_str), Some("Also offered"));
    });
    assert_eq!(harness.canopy.notices(), []);

    let effects = harness.with_root_widget_context(|_: &mut Stylegym, ctx| {
        focus_unique::<Selector<EffectOption>>(ctx)
    })?;
    press(&mut harness, 'j', 2)?;
    harness.key(key::KeyCode::Enter)?;
    harness.with_widget(effects, |selector: &mut Selector<EffectOption>| {
        assert_eq!(selector.chosen_index(), Some(2));
    });
    assert_eq!(harness.canopy.notices(), []);
    Ok(())
}

#[test]
fn the_badge_sample_reads_in_every_theme() -> Result<()> {
    let mut harness = setup_harness(Size::new(80, 24))?;
    show_tab(&mut harness, TEXT)?;
    for theme in Theme::ALL {
        let palette = theme.palette();
        harness.with_root_widget_context(|_: &mut Stylegym, ctx| {
            ctx.set_theme(palette);
            Ok(())
        })?;
        harness.render()?;
        let badge = harness.tbuf().style_of("Badge text sample");
        let badge = badge.expect("the text page shows the badge");
        assert_eq!(badge.fg, palette.fg, "{theme:?}");
        assert_ne!(badge.bg, palette.bg, "{theme:?}");
        let target = palette.fg.contrast_ratio(palette.bg).min(4.5);
        let ratio = badge.fg.contrast_ratio(badge.bg);
        assert!(ratio >= target, "{theme:?}: {ratio}, not {target}");
    }
    Ok(())
}

#[test]
fn italic_effect_excludes_styles_frame() -> Result<()> {
    let mut harness = setup_harness(Size::new(80, 24))?;
    show_tab(&mut harness, TEXT)?;

    harness.with_root_widget_context(|_: &mut Stylegym, ctx| {
        ctx.with_unique_descendant::<Selector<EffectOption>, _>(|selector, selector_ctx| {
            selector.select_by(selector_ctx, 7)?;
            selector.choose(selector_ctx)
        })
    })?;
    harness.render()?;

    let italic = PartialStyle::new().attrs(AttrSet::new(Attr::Italic));
    assert_on_screen(&harness, "Normal text sample");
    assert!(
        harness
            .tbuf()
            .contains_text_style("Normal text sample", &italic),
        "the sample is not italic:\n{}",
        harness.screen()
    );
    assert!(!harness.tbuf().contains_text_style("│", &italic));

    Ok(())
}

fn sample_and_frame_style(harness: &Harness) -> (ResolvedStyle, ResolvedStyle) {
    let frame = harness.canopy.with_root_view(|ctx| {
        let tabs = ctx.unique_descendant::<Tabs>(ctx.node_id());
        let tabs = tabs.expect("one row of tabs").expect("the tabs");
        let frame = ctx.parent_of(tabs).expect("the frame of the tabs");
        ctx.view_of(frame).expect("styles frame view").outer
    });
    let content = harness.locate("████ Red").expect("the red sample").tl;
    let border = Point {
        x: (frame.right() - 1) as u32,
        y: content.y,
    };
    let content = harness.buf().get(content).expect("red sample cell");
    let border = harness.buf().get(border).expect("styles border cell");
    assert_eq!(content.ch, '█');
    assert_eq!(border.ch, '│');
    (content.style, border.style)
}

fn select_invert_and_apply(harness: &mut Harness) -> Result<()> {
    harness.with_root_widget_context(|_: &mut Stylegym, ctx| {
        ctx.with_unique_descendant::<Selector<EffectOption>, _>(|selector, selector_ctx| {
            selector.select_by(selector_ctx, 4)?;
            selector.choose(selector_ctx)
        })
    })?;
    harness.render()
}

#[test]
fn a_click_and_enter_each_apply_the_chosen_effect() -> Result<()> {
    let mut harness = glyph_harness(Size::new(80, 24))?;
    show_tab(&mut harness, TEXT)?;
    let sample = |harness: &Harness| sample_and_frame_style(harness).0;
    let plain = sample(&harness);

    harness.click_text("Invert")?;
    harness.render()?;
    assert_ne!(sample(&harness), plain, "the click applies the effect");

    // The click gave the selector the keys.
    press(&mut harness, 'k', 4)?;
    harness.key(key::KeyCode::Enter)?;
    harness.render()?;
    assert_eq!(sample(&harness), plain, "Enter applies no effect");
    assert_eq!(harness.canopy.notices(), []);
    Ok(())
}

#[test]
fn modal_dimming_survives_effect_changes_without_accumulating() -> Result<()> {
    let mut effects_first = glyph_harness(Size::new(80, 24))?;
    show_tab(&mut effects_first, TEXT)?;
    let baseline = sample_and_frame_style(&effects_first);
    select_invert_and_apply(&mut effects_first)?;
    let undimmed_invert = sample_and_frame_style(&effects_first);
    effects_first
        .with_root_widget_context(|stylegym: &mut Stylegym, ctx| stylegym.show_modal(ctx))?;
    effects_first.render()?;
    let expected = sample_and_frame_style(&effects_first);
    assert_ne!(expected.0, undimmed_invert.0);
    assert_eq!(expected.1, baseline.1);

    let mut modal_first = glyph_harness(Size::new(80, 24))?;
    show_tab(&mut modal_first, TEXT)?;
    modal_first
        .with_root_widget_context(|stylegym: &mut Stylegym, ctx| stylegym.show_modal(ctx))?;
    select_invert_and_apply(&mut modal_first)?;
    assert_eq!(sample_and_frame_style(&modal_first), expected);
    for _ in 0..2 {
        modal_first
            .with_root_widget_context(|stylegym: &mut Stylegym, ctx| stylegym.apply_effects(ctx))?;
        modal_first.render()?;
        assert_eq!(sample_and_frame_style(&modal_first), expected);
    }
    modal_first
        .with_root_widget_context(|stylegym: &mut Stylegym, ctx| stylegym.hide_modal(ctx))?;
    modal_first.render()?;
    assert_eq!(sample_and_frame_style(&modal_first), undimmed_invert);
    Ok(())
}

#[test]
fn scrolled_pages_paint_the_rows_they_show() -> Result<()> {
    let mut harness = setup_harness(Size::new(80, 12))?;
    assert_on_screen(&harness, "Surfaces");
    assert_off_screen(&harness, "/magenta");
    let sheet = harness.locate("Surfaces").expect("the sheet").tl;
    wheel_down(&mut harness, sheet, 15)?;
    assert_on_screen(&harness, "/magenta");
    assert_off_screen(&harness, "Surfaces");

    show_tab(&mut harness, TEXT)?;
    assert_off_screen(&harness, "Underlined text sample");
    let page = harness.locate("Color Palette").expect("the page").tl;
    wheel_down(&mut harness, page, 3)?;
    assert_on_screen(&harness, "Underlined text sample");
    assert_off_screen(&harness, "Color Palette");
    Ok(())
}

#[test]
fn the_main_frame_shows_the_position_of_the_active_page() -> Result<()> {
    let mut harness = glyph_harness(Size::new(80, 12))?;
    assert!(
        thumb_rows(&harness, 79) > 0,
        "the palette page overflows:\n{}",
        harness.screen()
    );
    show_tab(&mut harness, SYNTAX)?;
    assert_eq!(
        thumb_rows(&harness, 79),
        0,
        "the syntax editors show their positions on their own frames:\n{}",
        harness.screen()
    );
    Ok(())
}

#[test]
fn focusing_an_offscreen_control_scrolls_the_widgets_page() -> Result<()> {
    let mut harness = setup_harness(Size::new(80, 12))?;
    show_tab(&mut harness, WIDGETS)?;
    assert_on_screen(&harness, "Pressed");
    assert_off_screen(&harness, "Also offered");

    harness.with_root_widget_context(|_stylegym: &mut Stylegym, ctx| {
        let selector = ctx
            .unique_descendant::<Selector<String>>(ctx.node_id())?
            .expect("the widgets page has a selector");
        ctx.set_focus(selector).map(|_| ())
    })?;
    harness.render()?;
    assert_on_screen(&harness, "Also offered");
    assert_off_screen(&harness, "Pressed");
    Ok(())
}
