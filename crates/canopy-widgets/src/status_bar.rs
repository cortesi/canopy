//! Single-line status bar container.

use canopy::{
    Context, Register, Setup, ViewContext, Widget,
    commands::CommandCall,
    error::{Error, Result},
    geom::Size,
    input::{BindingTarget, Intent},
    layout::{Edges, Layout, LayoutOverride, MeasureConstraints, Measurement, Sizing},
    render::Render,
    style::roles,
    text::{self, Span, SpanLine},
};

use crate::Container;

/// Columns between two widgets pinned to the right edge.
const HINT_GAP: u32 = 2;

/// Columns that stay blank between the two zones, at the end of the left one.
const ZONE_GAP: u32 = 1;

/// A single-line status bar for the top or bottom edge of an application.
///
/// The bar is a container. It fills its row with `status_bar`, keeps the
/// widgets added with [`StatusBar::with_left`] at the start, and pins the
/// widgets added with [`StatusBar::with_right`] to the end. The left zone
/// takes the columns that remain; the right zone measures its widgets, so it
/// keeps its natural width and squeezes the left zone first. In a bar with both
/// zones, the last column of the left one stays blank, so a long status never
/// touches the first hint.
///
/// A widget that paints a `status_bar` style path takes the bar's ground: a
/// role that names no paint falls back to the `status_bar` rule, so
/// `status_bar/text` and `status_bar/key` inherit the panel background.
///
/// The bar holds no focus and takes no input. A host gives it one row, usually
/// as a column's last or first child. The bar mounts once: its first mount
/// takes the widgets, so a mount after a tree edit that failed is an error.
pub struct StatusBar {
    /// The widgets of the bar, until it mounts.
    zones: Option<Zones>,
}

/// The widgets of a bar that has not mounted.
#[derive(Default)]
struct Zones {
    /// Widgets pinned to the left edge, in reading order.
    left: Vec<Box<dyn Widget>>,
    /// Widgets pinned to the right edge, in reading order.
    right: Vec<Box<dyn Widget>>,
}

impl StatusBar {
    /// Construct an empty status bar.
    pub fn new() -> Self {
        Self {
            zones: Some(Zones::default()),
        }
    }

    /// Add a widget at the left edge, after the widgets already added.
    #[must_use]
    pub fn with_left(mut self, widget: impl Into<Box<dyn Widget>>) -> Self {
        self.zones.get_or_insert_default().left.push(widget.into());
        self
    }

    /// Add a widget at the right edge, after the widgets already added.
    #[must_use]
    pub fn with_right(mut self, widget: impl Into<Box<dyn Widget>>) -> Self {
        self.zones.get_or_insert_default().right.push(widget.into());
        self
    }
}

impl Default for StatusBar {
    fn default() -> Self {
        Self::new()
    }
}

impl Widget for StatusBar {
    fn layout(&self) -> Layout {
        // The bar spans its parent's width and keeps one row, so a host can
        // add it as a column's first or last child without an override.
        Layout::row().flex_horizontal(1).fixed_height(1)
    }

    fn render(&mut self, rndr: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let area = ctx.view().view_rect_local();
        if area.w == 0 || area.h == 0 {
            return Ok(());
        }
        rndr.push_layer("status_bar");
        rndr.fill(roles::BACKGROUND, area, ' ')
    }

    fn on_mount(&mut self, context: &mut dyn Context) -> Result<()> {
        let zones = self.zones.take().ok_or_else(|| {
            Error::Invalid("the status bar mounted once already, so its widgets are gone".into())
        })?;
        let root = context.node_id();
        // The left zone gives up columns first; the right zone keeps what its
        // widgets measure.
        let mut row = Layout::row();
        if !zones.right.is_empty() {
            row = row.padding(Edges::new(0, ZONE_GAP, 0, 0));
        }
        let left = context.add_child(root, Container::new(row).named("left"))?;
        context.set_layout_override(left, LayoutOverride::new().flex_horizontal(1))?;
        let right = context.add_child(
            root,
            Container::new(Layout::row().gap(HINT_GAP)).named("right"),
        )?;
        context.set_layout_override(right, LayoutOverride::new().width(Sizing::Measure))?;
        for widget in zones.left {
            let child = context.create_detached_boxed(widget)?;
            context.attach(left, child)?;
        }
        for widget in zones.right {
            let child = context.create_detached_boxed(widget)?;
            context.attach(right, child)?;
        }
        Ok(())
    }
}

/// A key and what it does, drawn for a status bar.
///
/// The hint names an action, not a key: [`KeyHint::for_command`] and
/// [`KeyHint::for_intent`] resolve the key through binding discovery when the
/// hint mounts and whenever a binding, the mode stack, or the focus changes, so
/// the hint follows the bindings. [`KeyHint::register`] installs that resync. A
/// hint outside the open modal keeps its key until the modal closes.
///
/// It paints the bare `key` and `text` parts of whatever layer holds it, so
/// inside a status bar they resolve `status_bar/key` and `status_bar/text`. A
/// hint whose action no key reaches is collapsed: it takes no room in its row,
/// and no gap. A host that hides a hint with `Context::set_hidden` hides it
/// with a key and without one.
pub struct KeyHint {
    /// Action whose key the hint names.
    target: BindingTarget,
    /// Short action name, drawn after the key as `: label`.
    label: String,
    /// Label of the key last resolved, empty when no key reaches the action.
    key: String,
}

impl KeyHint {
    /// Construct a hint for the key that runs `call`.
    pub fn for_command(call: CommandCall, label: impl Into<String>) -> Self {
        Self::new(BindingTarget::Command(call), label)
    }

    /// Construct a hint for the key that offers `intent`.
    pub fn for_intent(intent: impl Into<Intent>, label: impl Into<String>) -> Self {
        Self::new(BindingTarget::Intent(intent.into()), label)
    }

    /// Construct a hint for `target`, with no key resolved yet.
    fn new(target: BindingTarget, label: impl Into<String>) -> Self {
        Self {
            target,
            label: label.into(),
            key: String::new(),
        }
    }

    /// Return the label of the key last resolved.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Return the label shown beside the key.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Return the label of the key that reaches the action now, empty when no
    /// key does.
    fn resolve(&self, ctx: &dyn ViewContext) -> String {
        ctx.key_for(&self.target)
            .map(|key| key.label())
            .unwrap_or_default()
    }

    /// Return the columns of the key and the label.
    fn width(&self) -> u32 {
        let mut width = text::width(&self.key);
        if !self.label.is_empty() {
            width = width
                .saturating_add(text::width(": "))
                .saturating_add(text::width(&self.label));
        }
        width
    }
}

impl Widget for KeyHint {
    fn layout(&self) -> Layout {
        Layout::column()
            .fixed_height(1)
            .collapsed(self.key.is_empty())
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        c.clamp(Size::new(self.width(), 1))
    }

    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.key = self.resolve(ctx);
        Ok(())
    }

    fn render(&mut self, rndr: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        let area = ctx.view().view_rect_local();
        if area.w == 0 || area.h == 0 {
            return Ok(());
        }
        let mut hint = SpanLine::from(Span::new(roles::KEY, &*self.key));
        if !self.label.is_empty() {
            hint.push(roles::TEXT, format!(": {}", self.label));
        }
        rndr.spans(area.line(0), &hint)?;
        Ok(())
    }
}

impl Register for KeyHint {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.register_binding_hook("key_hints", refresh_key_hints);
        Ok(())
    }
}

/// Resolve the key of every hint again, after a change of what the keys reach.
///
/// The keys of an open modal say nothing of the hints outside it, so those keep
/// the keys that they had, and resolve again as the modal closes.
fn refresh_key_hints(ctx: &mut dyn Context) -> Result<()> {
    let hints: Vec<_> = ctx.descendants::<KeyHint>(ctx.root_id()).collect();
    for hint in hints {
        if !ctx.modal_admits(hint) {
            continue;
        }
        let (key, changed) = ctx.with_widget(hint, |hint: &KeyHint| {
            let key = hint.resolve(&*ctx);
            let changed = key != hint.key;
            Ok((key, changed))
        })?;
        // An update lays the tree out again, so a key that stays makes none.
        if changed {
            ctx.update(hint, |hint: &mut KeyHint| hint.key = key)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use canopy::{
        CanopyBuilder, NodeId, NodeName,
        input::{IntentName, ModalOptions},
        testing::harness::Harness,
    };

    use super::*;
    use crate::{Root, Text, remount_test_support::attach_after_rollback};

    /// A hint for a placeholder intent, with `key` resolved.
    fn hint(key: &str, label: &str) -> KeyHint {
        let mut hint = KeyHint::for_intent(IntentName::new("app.help"), label);
        hint.key = key.into();
        hint
    }

    #[test]
    fn a_bar_that_mounts_again_reports_its_missing_widgets() -> Result<()> {
        let mut harness = Harness::new(Container::new(Layout::fill()))?;
        harness.with_root_widget_context(|_: &mut Container, ctx| {
            let bar = ctx.create_detached(StatusBar::new().with_left(Text::new("demo")))?;
            let error = attach_after_rollback(ctx, bar.into())
                .expect_err("the first mount took the widgets")
                .to_string();
            assert!(error.contains("mounted once already"), "{error}");
            Ok(())
        })
    }

    #[test]
    fn a_hint_takes_its_key_label_and_separator() {
        assert_eq!(hint("ctrl+g", "help").width(), 12);
    }

    #[test]
    fn a_hint_with_no_label_takes_only_its_key() {
        assert_eq!(hint("x", "").width(), 1);
    }

    #[test]
    fn a_hint_with_no_key_is_collapsed() {
        assert!(hint("", "help").layout().collapsed);
        assert!(!hint("x", "help").layout().collapsed);
    }

    /// A part of a [`Desk`] that takes the focus under its own name.
    struct Part(&'static str);

    impl Widget for Part {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
            true
        }

        fn name(&self) -> NodeName {
            NodeName::new(self.0)
        }
    }

    /// An application of two parts and a dialog over a bar of three hints.
    #[derive(Default)]
    struct Desk {
        /// The two parts and the dialog.
        parts: Vec<NodeId>,
    }

    impl Widget for Desk {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            let desk = ctx.node_id();
            let one = ctx.add_child(desk, Part("one"))?;
            let two = ctx.add_child(desk, Part("two"))?;
            let bar = StatusBar::new()
                .with_right(KeyHint::for_command(
                    Root::call_toggle_palette(),
                    "commands",
                ))
                .with_right(KeyHint::for_command(Root::call_toggle_help(), "help"))
                .with_right(KeyHint::for_command(Root::call_toggle_notices(), "notices"));
            ctx.add_child(desk, bar)?;
            let dialog = ctx.add_modal(Part("dialog"))?;
            self.parts = vec![one.into(), two.into(), dialog.into()];
            Ok(())
        }
    }

    /// Return a desk under a root, its parts, and its hints. The keys `p` and
    /// `n` open the commands and the notices, and no key opens the help.
    fn desk() -> Result<(Harness, Vec<NodeId>, Vec<NodeId>)> {
        let mut canopy = CanopyBuilder::new()
            .configure(Root::register)
            .script(
                "keys",
                r#"canopy.keymap({
                    { key = "p", description = "Commands", action = command.root.toggle_palette() },
                    { key = "n", description = "Notices", action = command.root.toggle_notices() },
                })"#,
            )
            .build()?;
        Root::new().install(&mut canopy, Desk::default())?;
        let mut harness = Harness::from_canopy(canopy, Size::new(40, 3))?;
        harness.render()?;
        let parts = harness.with_unique(|desk: &mut Desk, _| Ok(desk.parts.clone()))?;
        let hints = harness.canopy.with_root_view(|ctx| {
            ctx.descendants::<KeyHint>(ctx.root_id())
                .map(NodeId::from)
                .collect()
        });
        Ok((harness, parts, hints))
    }

    /// Render, and return the row of the bar without its blank start.
    fn bar_row(harness: &mut Harness) -> Result<String> {
        harness.render()?;
        let row = harness.tbuf().lines().pop().expect("the bar has a row");
        Ok(row.trim_start().to_owned())
    }

    #[test]
    fn a_hint_whose_command_has_no_key_takes_no_gap() -> Result<()> {
        let (mut harness, ..) = desk()?;
        assert_eq!(bar_row(&mut harness)?, "p: commands  n: notices");
        harness.script(
            r#"canopy.bind({ key = "h", description = "Help", action = command.root.toggle_help() })
            canopy.unbind_key("n")"#,
        )?;
        assert_eq!(bar_row(&mut harness)?, "p: commands  h: help");
        harness.script(r#"canopy.unbind_key("h")"#)?;
        assert_eq!(bar_row(&mut harness)?, "p: commands");
        Ok(())
    }

    #[test]
    fn a_hint_that_its_host_hides_stays_hidden_with_a_key() -> Result<()> {
        let (mut harness, _, hints) = desk()?;
        let help = hints[1];
        let hide = |harness: &mut Harness, hidden| {
            harness
                .canopy
                .with_root_context(|ctx| ctx.set_hidden(help, hidden).map(drop))
        };
        hide(&mut harness, true)?;
        harness.script(
            r#"canopy.bind({ key = "h", description = "Help", action = command.root.toggle_help() })"#,
        )?;
        let without = "p: commands  n: notices";
        assert_eq!(bar_row(&mut harness)?, without, "the host hides the hint");
        hide(&mut harness, false)?;
        assert_eq!(bar_row(&mut harness)?, "p: commands  h: help  n: notices");
        harness.script(r#"canopy.unbind_key("h")"#)?;
        hide(&mut harness, false)?;
        assert_eq!(bar_row(&mut harness)?, without, "the hint has no key");
        Ok(())
    }

    #[test]
    fn a_hint_follows_the_focus_and_keeps_its_key_under_a_modal() -> Result<()> {
        let (mut harness, parts, hints) = desk()?;
        harness.script(
            r#"canopy.unbind_key("n")
            canopy.bind({
                key = "h",
                path = "two",
                description = "Help",
                action = command.root.toggle_help(),
            })"#,
        )?;
        let focus = |harness: &mut Harness, part: NodeId| {
            harness
                .canopy
                .with_root_context(|ctx| ctx.set_focus(part).map(drop))
        };
        for (part, row) in [
            (parts[0], "p: commands"),
            (parts[1], "p: commands  h: help"),
            (parts[0], "p: commands"),
            (parts[1], "p: commands  h: help"),
        ] {
            focus(&mut harness, part)?;
            assert_eq!(bar_row(&mut harness)?, row);
        }

        // The dialog takes the keys, and the bar beneath it stays as it was.
        let dialog = parts[2];
        let token = harness.with_unique(|_: &mut Desk, ctx| {
            ctx.open_modal(ModalOptions::new(ctx.node_id(), dialog, dialog))
        })?;
        harness.render()?;
        harness.canopy.with_root_view(|ctx| {
            assert_eq!(ctx.focused_node(), Some(dialog));
            let key = |hint| ctx.with_widget(hint, |hint: &KeyHint| Ok(hint.key().to_owned()));
            assert_eq!(key(hints[0])?, "p");
            assert_eq!(key(hints[1])?, "h");
            Ok::<_, Error>(())
        })?;
        harness
            .canopy
            .with_root_context(|ctx| ctx.close_modal(token))?;
        focus(&mut harness, parts[0])?;
        assert_eq!(bar_row(&mut harness)?, "p: commands");
        Ok(())
    }
}
