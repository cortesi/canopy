//! Status items: the styled spans a widget exposes for a status line.
//!
//! A widget describes its status with
//! [`Widget::status`](crate::Widget::status), and a status line asks its
//! sources for their items as it renders, so the line follows their state with
//! no update calls. Each span names a style path, which resolves under the
//! layer of the line that draws it, so a host styles status through its
//! ordinary rules.

use std::borrow::Cow;

use crate::{
    icon::Icon,
    text::{Span, SpanLine},
};

/// The end of a status line an item gathers at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatusSide {
    /// The start of the line, after the items before it.
    #[default]
    Start,
    /// The end of the line, before the items after it.
    End,
}

/// One unit of status: a group of spans that shows, shortens, or hides as a
/// whole.
///
/// When a line cannot fit every item, it shortens the item of lowest priority
/// that has a compact form, and otherwise hides it, until the rest fit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusItem {
    /// Stable identity, for scripts and tests.
    pub id: Cow<'static, str>,
    /// The end of the line the item gathers at.
    pub side: StatusSide,
    /// How long the item keeps its place: a line short of room shortens and
    /// hides items of lower priority first.
    pub priority: i32,
    /// The spans the item shows.
    pub spans: SpanLine<'static>,
    /// Shorter spans the item shows before it hides, when the full ones do not
    /// fit.
    pub compact: Option<SpanLine<'static>>,
}

impl StatusItem {
    /// An empty item at the start of the line, of priority zero.
    pub fn new(id: impl Into<Cow<'static, str>>) -> Self {
        Self {
            id: id.into(),
            side: StatusSide::Start,
            priority: 0,
            spans: SpanLine::new(),
            compact: None,
        }
    }

    /// Gather the item at the end of the line.
    #[must_use]
    pub fn at_end(mut self) -> Self {
        self.side = StatusSide::End;
        self
    }

    /// Set the item's priority.
    #[must_use]
    pub fn priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    /// Append `text` in the style path `style`.
    #[must_use]
    pub fn span(
        mut self,
        style: impl Into<Cow<'static, str>>,
        text: impl Into<Cow<'static, str>>,
    ) -> Self {
        self.spans.push(style, text);
        self
    }

    /// Append an inline image `icon` in `style` with plain-text `fallback`.
    #[must_use]
    pub fn icon(
        mut self,
        style: impl Into<Cow<'static, str>>,
        icon: Icon<'static>,
        fallback: impl Into<Cow<'static, str>>,
    ) -> Self {
        self.spans.push_icon(style, icon, fallback);
        self
    }

    /// Append spans.
    #[must_use]
    pub fn spans(mut self, spans: impl IntoIterator<Item = Span<'static>>) -> Self {
        self.spans.extend(spans);
        self
    }

    /// Set the shorter spans the item shows before it hides.
    #[must_use]
    pub fn compact(mut self, spans: impl Into<SpanLine<'static>>) -> Self {
        self.compact = Some(spans.into());
        self
    }

    /// Return whether the item shows nothing.
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }
}
