//! Selector widget for choosing one value from a visible list.

use canopy::{
    Context, EventOutcome, Register, Setup, ViewContext, Widget, derive_commands,
    error::Result,
    geom::{Rect, Size},
    input::{Event, Intent},
    layout::{CanvasContext, MeasureConstraints, Measurement},
    render::Render,
    runtime::WidgetSemantics,
    style::roles,
    text::{self, Truncate},
};

use crate::{
    label::{self, ItemLabel},
    rows::{Row, Rows},
};

/// The glyphs a selector draws before an unchosen and the chosen item.
const CHOICE_GLYPHS: (&str, &str) = ("( ) ", "(•) ");

/// A single-choice widget that shows every item.
///
/// The selection is the cursor that navigation moves; [`Selector::choose`]
/// makes the selected item the choice. Navigation scrolls the selected row
/// into view after layout. A label too wide for the view is cut. A host that
/// changes its item set calls [`Selector::set_items`], which reinstalls both
/// the items and the choice.
pub struct Selector<T>
where
    T: ItemLabel,
{
    /// Available items.
    items: Vec<T>,
    /// A row for each item, with the item's key.
    rows: Rows<String>,
    /// The chosen index, if any.
    chosen: Option<usize>,
    /// Optional semantic label.
    label: Option<String>,
    /// Glyphs drawn before an unchosen and the chosen item.
    glyphs: (&'static str, &'static str),
}

#[derive_commands]
impl<T> Selector<T>
where
    T: ItemLabel + 'static,
{
    /// Create a new selector with the given items and no choice.
    pub fn new(items: Vec<T>) -> Self {
        let mut selector = Self {
            items: Vec::new(),
            rows: Rows::new(),
            chosen: None,
            label: None,
            glyphs: CHOICE_GLYPHS,
        };
        selector.set_items(items, None);
        selector
    }

    /// Set the semantic label.
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Start with `index` chosen and selected; an out-of-range index is
    /// ignored.
    #[must_use]
    pub fn with_chosen(mut self, index: usize) -> Self {
        if self.rows.select_row(index) {
            self.chosen = Some(index);
        }
        self
    }

    /// Replace the choice glyphs, unchosen first.
    #[must_use]
    pub fn with_glyphs(mut self, unchosen: &'static str, chosen: &'static str) -> Self {
        self.glyphs = (unchosen, chosen);
        self
    }

    /// Replace the items and the chosen index, in place.
    ///
    /// A choice outside the new items is dropped. The selection moves to the
    /// choice, or to the first item without one.
    pub fn set_items(&mut self, items: Vec<T>, chosen: Option<usize>) {
        self.rows = Rows::new();
        self.rows.set(items.iter().map(|item| Row::new(item.key())));
        self.chosen = chosen.filter(|&index| self.rows.select_row(index));
        self.items = items;
    }

    /// Return the index of the selected item, or `None` without items.
    #[must_use]
    pub fn selected_index(&self) -> Option<usize> {
        self.rows.selected_row()
    }

    /// Return the chosen index.
    #[must_use]
    pub fn chosen_index(&self) -> Option<usize> {
        self.chosen
    }

    /// Return the chosen item.
    #[must_use]
    pub fn chosen(&self) -> Option<&T> {
        self.chosen.and_then(|index| self.items.get(index))
    }

    /// Make the selected item the choice. Without items this does nothing.
    #[command]
    pub fn choose(&mut self, _c: &mut dyn Context) -> Result<()> {
        if let Some(selected) = self.rows.selected_row() {
            self.chosen = Some(selected);
        }
        Ok(())
    }

    /// Move the selection by a signed offset.
    #[command]
    pub fn select_by(&mut self, c: &mut dyn Context, delta: i32) -> Result<()> {
        self.rows.select_by(c, delta);
        Ok(())
    }

    /// Select the first item.
    #[command]
    pub fn select_first(&mut self, c: &mut dyn Context) -> Result<()> {
        self.rows.select_first(c);
        Ok(())
    }

    /// Select the last item.
    #[command]
    pub fn select_last(&mut self, c: &mut dyn Context) -> Result<()> {
        self.rows.select_last(c);
        Ok(())
    }

    /// Move the selection by whole pages.
    /// @param delta Negative values move up; positive values move down.
    #[command]
    pub fn page(&mut self, c: &mut dyn Context, delta: i32) -> Result<()> {
        self.rows.page(c, delta);
        Ok(())
    }

    /// Return the unclamped size that shows every item whole.
    ///
    /// Every row reserves the wider choice glyph, so choosing an item never
    /// changes the width.
    fn content_size(&self) -> Size {
        let glyph_width = text::width(self.glyphs.0).max(text::width(self.glyphs.1));
        let width = glyph_width.saturating_add(label::widest(&self.items));
        Size::new(width, self.rows.height())
    }
}

impl<T> Register for Selector<T>
where
    T: ItemLabel + 'static,
{
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()
    }
}

impl<T> Widget for Selector<T>
where
    T: ItemLabel + 'static,
{
    fn on_event(&mut self, event: &Event, ctx: &mut dyn Context) -> Result<EventOutcome> {
        if let Event::Mouse(mouse) = event
            && self.rows.press(ctx, mouse).is_some()
        {
            self.choose(ctx)?;
        }
        // Ignore so mouse bindings can also fire, for example to trigger
        // effects.
        Ok(EventOutcome::Ignore)
    }

    fn accepts_intent(&self, intent: Intent, _ctx: &dyn ViewContext) -> bool {
        intent.nav().is_some_and(|nav| self.rows.accepts(nav))
    }

    fn on_intent(&mut self, intent: Intent, ctx: &mut dyn Context) -> Result<()> {
        if let Some(nav) = intent.nav() {
            self.rows.navigate(ctx, nav);
        }
        Ok(())
    }

    fn semantics(&self, _ctx: &dyn ViewContext) -> Result<WidgetSemantics> {
        Ok(WidgetSemantics {
            role: Some("selector".into()),
            label: self.label.clone(),
            value: self.chosen().map(|item| item.label().to_owned()),
            ..WidgetSemantics::default()
        })
    }

    fn render(&mut self, rndr: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        rndr.push_layer("selector");
        for visible in self.rows.visible(&ctx.view()) {
            let chosen = self.chosen == Some(visible.row);
            let state = if visible.selected {
                Some(roles::selection(ctx.is_focused()))
            } else {
                chosen.then_some("chosen")
            };
            label::paint(
                rndr,
                visible.area.line(0),
                state,
                if chosen { self.glyphs.1 } else { self.glyphs.0 },
                &self.items[visible.row],
                0,
                Truncate::End,
            )?;
        }
        Ok(())
    }

    fn measure(&self, c: MeasureConstraints) -> Measurement {
        c.clamp(self.content_size())
    }

    fn canvas(&self, view: Size, _ctx: &CanvasContext) -> Size {
        // Rows are cut to the view rather than scrolled sideways, so only
        // their count can exceed it.
        Size::new(view.w, self.rows.height())
    }

    fn reveal_anchor(&self, content: Size) -> Option<Rect> {
        self.rows.anchor(content)
    }

    fn accept_focus(&self, _ctx: &dyn ViewContext) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use canopy::CanopyBuilder;

    use super::*;

    /// Three string items.
    fn items() -> Vec<String> {
        ["Option 1", "Option 2", "Option 3"]
            .map(String::from)
            .to_vec()
    }

    #[test]
    fn a_new_selector_selects_the_first_item_and_chooses_nothing() {
        let selector = Selector::new(items());
        assert_eq!(selector.selected_index(), Some(0));
        assert_eq!(selector.chosen_index(), None);
    }

    #[test]
    fn choose_takes_the_selection_and_replaces_the_choice() -> Result<()> {
        let mut selector = Selector::new(items());
        CanopyBuilder::new().build()?.with_root_context(|ctx| {
            selector.choose(ctx)?;
            assert_eq!(selector.chosen_index(), Some(0));
            selector.select_by(ctx, 2)?;
            assert_eq!(selector.chosen_index(), Some(0), "moving never chooses");
            selector.choose(ctx)?;
            assert_eq!(selector.chosen(), Some(&"Option 3".to_string()));
            selector.select_by(ctx, 99)?;
            assert_eq!(selector.selected_index(), Some(2));
            selector.select_by(ctx, -99)?;
            assert_eq!(selector.selected_index(), Some(0));
            assert_eq!(selector.chosen_index(), Some(2));
            Ok(())
        })
    }

    #[test]
    fn content_width_measures_the_choice_glyphs() {
        let items = || vec!["ab".to_string(), "abcd".to_string()];
        assert_eq!(Selector::new(items()).content_size(), Size::new(8, 2));
        assert_eq!(
            Selector::new(items()).with_glyphs("", "✓ ").content_size(),
            Size::new(6, 2),
            "the wider glyph sets the width"
        );
        assert_eq!(
            Selector::new(items())
                .with_glyphs("【 】", "【x】")
                .content_size(),
            Size::new(9, 2),
            "wide glyphs count their display columns"
        );
        assert_eq!(
            Selector::new(vec!["日本".to_string()]).content_size(),
            Size::new(8, 1),
            "labels count display columns"
        );
    }

    #[test]
    fn show_replaces_items_and_the_choice() {
        let mut selector = Selector::new(vec!["a".to_string(), "b".to_string()]);
        selector.set_items(
            vec!["x".to_string(), "y".to_string(), "z".to_string()],
            Some(2),
        );
        assert_eq!(selector.chosen_index(), Some(2));
        assert_eq!(
            selector.selected_index(),
            Some(2),
            "the selection starts on the choice"
        );
        selector.set_items(vec!["x".to_string()], Some(9));
        assert_eq!(
            selector.chosen_index(),
            None,
            "an out-of-range choice drops"
        );
        assert_eq!(selector.selected_index(), Some(0));
    }

    #[test]
    fn glyphs_and_semantics_report_the_choice() -> Result<()> {
        let mut selector = Selector::new(vec!["Size".to_string(), "Modified".to_string()])
            .with_label("Sort")
            .with_glyphs("· ", "✓ ");
        assert_eq!(selector.glyphs, ("· ", "✓ "));
        selector.set_items(vec!["Size".to_string(), "Modified".to_string()], Some(1));
        let semantics = CanopyBuilder::new()
            .build()?
            .with_root_view(|ctx| selector.semantics(ctx))?;
        assert_eq!(semantics.role.as_deref(), Some("selector"));
        assert_eq!(semantics.label.as_deref(), Some("Sort"));
        assert_eq!(semantics.value.as_deref(), Some("Modified"));
        Ok(())
    }

    #[test]
    fn an_empty_selector_selects_and_chooses_nothing() -> Result<()> {
        let mut selector = Selector::<String>::new(Vec::new());
        CanopyBuilder::new().build()?.with_root_context(|ctx| {
            selector.choose(ctx)?;
            selector.select_by(ctx, 1)?;
            selector.select_first(ctx)?;
            selector.select_last(ctx)?;
            selector.page(ctx, 1)
        })?;

        assert_eq!(selector.selected_index(), None);
        assert_eq!(selector.chosen_index(), None);
        Ok(())
    }
}
