//! Display labels for list-style widgets, and the drawing of one.

use canopy::{
    error::Result,
    geom::Line,
    render::Render,
    style::roles,
    text::{self, Span, SpanLine, Truncate},
};

/// An item that renders as one line of text.
pub trait ItemLabel {
    /// Return the display label for this item.
    fn label(&self) -> &str;

    /// Return what names the item in its list when its label, its state, or
    /// its place changes. A list keeps its selection by this key.
    ///
    /// The default is the label. An item whose label can change, or that can
    /// share its label with another item of the list, returns something else.
    /// When two items share a key, the key names the first of them.
    fn key(&self) -> String {
        self.label().to_owned()
    }

    /// Return whether the item shows muted, such as an item that cannot be
    /// used now. A muted item can still be selected.
    fn muted(&self) -> bool {
        false
    }

    /// Return the label as styled spans, which join to [`ItemLabel::label`],
    /// or nothing to show it as one span. Spans that do not join to the label
    /// show nothing of their own, and the label shows as one span.
    ///
    /// The style of a span is a role. A list paints each span with its role
    /// beneath the style of the row: `text/<role>`, `muted/<role>`, or the
    /// selection role and the role of the span. A role without a rule of its
    /// own takes the style of the row, so a muted or selected row reads as one
    /// unless a theme says otherwise.
    fn spans(&self) -> &[Span<'_>] {
        &[]
    }

    /// Return the heading of the group the item belongs to, or `None` for an
    /// item in no group.
    ///
    /// A list that groups its items shows one heading above each run of
    /// adjacent items in the same group, and indents those items under it.
    /// Only the items take the selection, so the host orders the items to
    /// keep each group together.
    fn group(&self) -> Option<&str> {
        None
    }

    /// Return the text a filter searches for this item. The default is the
    /// label. An item can return more text, such as names or tags that its
    /// label leaves out.
    fn search_text(&self) -> &str {
        self.label()
    }

    /// Return when a list shows the item. The default shows it always.
    fn visibility(&self) -> ItemVisibility {
        ItemVisibility::Always
    }
}

/// When a list shows an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ItemVisibility {
    /// The item shows without a filter, and while a filter matches it.
    #[default]
    Always,
    /// The item shows only without a filter, such as a shortcut to an item
    /// that a filter finds in its own place.
    WithoutFilter,
    /// The item shows only while a filter matches it, such as an item that
    /// a search reaches from a list of summaries.
    WithFilter,
}

impl ItemLabel for String {
    fn label(&self) -> &str {
        self
    }
}

impl ItemLabel for &str {
    fn label(&self) -> &str {
        self
    }
}

/// Return the columns of the widest label of `items`, or 0 without items.
pub fn widest<T: ItemLabel>(items: &[T]) -> u32 {
    items
        .iter()
        .map(|item| text::width(item.label()))
        .max()
        .unwrap_or(0)
}

/// Return the style of the row of `item`: `state`, if the row stands out, or
/// else `muted` for a muted item, and `text` for the rest.
pub fn row_style<'a>(state: Option<&'a str>, item: &impl ItemLabel) -> &'a str {
    match state {
        Some(state) => state,
        None if item.muted() => "muted",
        None => roles::TEXT,
    }
}

/// Draw `item` as one row of a list, over the whole of `line`.
///
/// `state` is the style of a row that stands out, such as the selection, and
/// [`row_style`] gives the style of any row. The row shows `lead` and then the
/// label, whose spans paint beneath the style of the row, as
/// [`ItemLabel::spans`] says. A label too wide for the line is cut at the end
/// that `truncate` names, and leaves `gutter` columns blank after it.
pub fn paint(
    render: &mut Render,
    line: Line,
    state: Option<&str>,
    lead: &str,
    item: &impl ItemLabel,
    gutter: u32,
    truncate: Truncate,
) -> Result<()> {
    let lead = SpanLine::from(Span::new(row_style(state, item), lead));
    paint_with_lead(render, line, state, &lead, item, gutter, truncate)
}

/// Draw `item` as one row of a list using pre-built `lead` spans (allowing
/// callers such as `Selector` to place inline icons in the lead gutter).
pub fn paint_with_lead(
    render: &mut Render,
    line: Line,
    state: Option<&str>,
    lead: &SpanLine<'_>,
    item: &impl ItemLabel,
    gutter: u32,
    truncate: Truncate,
) -> Result<()> {
    let style = row_style(state, item);
    let label = item.label();
    let spans = item.spans();
    let joined = spans.iter().flat_map(|span| span.text.chars());
    let shown: SpanLine<'_> = if joined.eq(label.chars()) {
        spans
            .iter()
            .map(|span| span.clone().with_style(format!("{style}/{}", span.style)))
            .collect()
    } else {
        Span::new(style, label).into()
    };
    let room = line.w.saturating_sub(lead.width()).saturating_sub(gutter);
    let shown = shown.fit(room, truncate);
    render.fill(style, line.rect(), ' ')?;
    render.spans_over(line, style, lead.spans().iter().chain(&shown))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_widest_label_measures_display_columns() {
        assert_eq!(widest::<&str>(&[]), 0);
        assert_eq!(widest(&["ab", "abcd", "a"]), 4);
        assert_eq!(widest(&["日本"]), 4, "wide graphemes count double");
    }

    #[test]
    fn an_item_is_named_by_its_label_unless_it_says_otherwise() {
        assert_eq!("one".key(), "one");
        assert_eq!(String::from("two").key(), "two");
    }
}
