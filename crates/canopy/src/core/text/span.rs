//! Styled text: spans, and lines of them.

use std::{borrow::Cow, ops::Range, slice, vec};

use super::{Truncate, split_end, split_start, width};
use crate::{icon::Icon, style::roles};

/// Text in one style, optionally backed by an inline image [`Icon`].
///
/// A span measures and paints on its own, so a grapheme cluster belongs in one
/// span. When [`Self::icon`] is `Some`, [`Self::text`] holds the single
/// authoritative plain-text fallback padded to the icon's cell footprint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span<'a> {
    /// Style path that the text resolves, under the layers of its painter.
    pub style: Cow<'a, str>,
    /// The text, or the plain-text fallback when [`Self::icon`] is `Some`.
    pub text: Cow<'a, str>,
    /// Optional inline image icon rendered when Kitty placeholders are active.
    pub icon: Option<Icon<'a>>,
}

impl<'a> Span<'a> {
    /// `text` in the style path `style`, in the argument order of
    /// [`Render::text`](crate::render::Render::text).
    pub fn new(style: impl Into<Cow<'a, str>>, text: impl Into<Cow<'a, str>>) -> Self {
        Self {
            style: style.into(),
            text: text.into(),
            icon: None,
        }
    }

    /// `text` in the [`TEXT`](roles::TEXT) style.
    pub fn plain(text: impl Into<Cow<'a, str>>) -> Self {
        Self::new(roles::TEXT, text)
    }

    /// An inline image `icon` in `style`, using `fallback` when image icons
    /// are inactive or unavailable.
    ///
    /// `fallback` should measure at most `icon.cols()` display columns and is
    /// right-padded with spaces to match `icon.cols()` so layout widths agree
    /// across image and fallback modes.
    pub fn icon(
        style: impl Into<Cow<'a, str>>,
        icon: Icon<'a>,
        fallback: impl Into<Cow<'a, str>>,
    ) -> Self {
        let cols = u32::from(icon.cols());
        let mut fallback = fallback.into();
        let fallback_width = width(&fallback);
        debug_assert!(
            fallback_width <= cols,
            "icon {:?} fallback {:?} measures {} columns, exceeding icon.cols() = {}",
            icon.name(),
            fallback,
            fallback_width,
            cols
        );
        if fallback_width < cols {
            let pad = usize::try_from(cols - fallback_width).unwrap_or(0);
            let mut owned = fallback.into_owned();
            for _ in 0..pad {
                owned.push(' ');
            }
            fallback = Cow::Owned(owned);
        }
        Self {
            style: style.into(),
            text: fallback,
            icon: Some(icon),
        }
    }

    /// Replace the style path of this span while preserving its text and icon.
    #[must_use]
    pub fn with_style(mut self, style: impl Into<Cow<'a, str>>) -> Self {
        self.style = style.into();
        self
    }

    /// Return the columns that the span takes, saturating at `u32::MAX`.
    pub fn width(&self) -> u32 {
        width(&self.text)
    }

    /// Return the bytes `range` of the span's text, in its style. The range
    /// must lie on character boundaries.
    fn slice(self, range: Range<usize>) -> Self {
        let full = range.start == 0 && range.end == self.text.len();
        let text = match self.text {
            Cow::Borrowed(text) => Cow::Borrowed(&text[range]),
            Cow::Owned(mut text) => {
                text.truncate(range.end);
                text.drain(..range.start);
                Cow::Owned(text)
            }
        };
        Self {
            text,
            icon: if full { self.icon } else { None },
            ..self
        }
    }
}

/// Spans that read as one line.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpanLine<'a> {
    /// The spans from left to right.
    spans: Vec<Span<'a>>,
}

impl<'a> SpanLine<'a> {
    /// Construct a line with no spans.
    pub const fn new() -> Self {
        Self { spans: Vec::new() }
    }

    /// Add `text` in the style path `style` at the end of the line.
    pub fn push(&mut self, style: impl Into<Cow<'a, str>>, text: impl Into<Cow<'a, str>>) {
        self.spans.push(Span::new(style, text));
    }

    /// Add an inline image `icon` in `style` with plain-text `fallback` at the
    /// end of the line.
    pub fn push_icon(
        &mut self,
        style: impl Into<Cow<'a, str>>,
        icon: Icon<'a>,
        fallback: impl Into<Cow<'a, str>>,
    ) {
        self.spans.push(Span::icon(style, icon, fallback));
    }

    /// Return the spans from left to right.
    pub fn spans(&self) -> &[Span<'a>] {
        &self.spans
    }

    /// Return the text of all spans, joined.
    pub fn text(&self) -> String {
        self.spans.iter().map(|span| &*span.text).collect()
    }

    /// Return the columns that the spans take, saturating at `u32::MAX`.
    pub fn width(&self) -> u32 {
        self.spans
            .iter()
            .map(Span::width)
            .fold(0, u32::saturating_add)
    }

    /// Return whether the line shows no text.
    pub fn is_empty(&self) -> bool {
        self.spans.iter().all(|span| span.text.is_empty())
    }

    /// Cut the line to `width` columns at the end that `truncate` names, by
    /// the rules of [`split_end`] and [`split_start`].
    ///
    /// The marker takes the style of the span that it stands beside. When
    /// only the marker fits, it takes the style of the span at the kept end. A
    /// line that fits is unchanged, and a width of zero gives an empty line.
    /// Icon spans are atomic: an icon that would be sliced by the cut is
    /// dropped whole rather than half-rendered.
    #[must_use]
    pub fn fit(self, width: u32, truncate: Truncate) -> Self {
        if width == 0 {
            return Self::new();
        }
        if self.width() <= width {
            return self;
        }
        let text = self.text();
        let budget = usize::try_from(width).unwrap_or(usize::MAX);
        // The kept bytes of the joined text, and the byte beside the marker.
        let (mut kept, mut marker, mut beside) = match truncate {
            Truncate::End => {
                let (kept, marker) = split_end(&text, budget);
                (0..kept.len(), marker, kept.len().saturating_sub(1))
            }
            Truncate::Start => {
                let (marker, kept) = split_start(&text, budget);
                let start = text.len() - kept.len();
                (start..text.len(), marker, start.min(text.len() - 1))
            }
        };
        // Icon spans are atomic: if the cut lands inside an icon span, back
        // the kept slice out past that icon so it is dropped whole.
        if self.spans.iter().any(|span| span.icon.is_some()) {
            let mut offset = 0;
            for span in &self.spans {
                let end = offset + span.text.len();
                if span.icon.is_some() && kept.start < end && kept.end > offset {
                    let fully_kept = kept.start <= offset && end <= kept.end;
                    if !fully_kept {
                        match truncate {
                            Truncate::End => {
                                kept.end = offset;
                                beside = kept.end.saturating_sub(1);
                                if kept.is_empty() && marker == " …" {
                                    marker = "…";
                                }
                            }
                            Truncate::Start => {
                                kept.start = end;
                                beside = kept.start.min(text.len().saturating_sub(1));
                                if kept.is_empty() && marker == "… " {
                                    marker = "…";
                                }
                            }
                        }
                    }
                }
                offset = end;
            }
        }
        let mut line = Self::new();
        let mut start = 0;
        for span in self.spans {
            let end = start + span.text.len();
            let mark = (!marker.is_empty() && (start..end).contains(&beside))
                .then(|| Span::new(span.style.clone(), marker));
            let part = kept.start.clamp(start, end) - start..kept.end.clamp(start, end) - start;
            let part = (!part.is_empty()).then(|| span.slice(part));
            let pieces = match truncate {
                Truncate::End => [part, mark],
                Truncate::Start => [mark, part],
            };
            line.extend(pieces.into_iter().flatten());
            start = end;
        }
        line
    }

    /// Add blanks in the [`TEXT`](roles::TEXT) style up to `width` columns. A
    /// wider line is unchanged.
    #[must_use]
    pub fn pad(mut self, width: u32) -> Self {
        let blanks = usize::try_from(width.saturating_sub(self.width())).unwrap_or(usize::MAX);
        if blanks > 0 {
            self.push(roles::TEXT, " ".repeat(blanks));
        }
        self
    }
}

impl<'a> From<Span<'a>> for SpanLine<'a> {
    fn from(span: Span<'a>) -> Self {
        Self { spans: vec![span] }
    }
}

/// `None` is a line with no spans, for text that may be absent.
impl<'a> From<Option<Span<'a>>> for SpanLine<'a> {
    fn from(span: Option<Span<'a>>) -> Self {
        span.into_iter().collect()
    }
}

impl<'a> From<Vec<Span<'a>>> for SpanLine<'a> {
    fn from(spans: Vec<Span<'a>>) -> Self {
        Self { spans }
    }
}

impl<'a, const N: usize> From<[Span<'a>; N]> for SpanLine<'a> {
    fn from(spans: [Span<'a>; N]) -> Self {
        Self {
            spans: spans.into(),
        }
    }
}

impl<'a> FromIterator<Span<'a>> for SpanLine<'a> {
    fn from_iter<I: IntoIterator<Item = Span<'a>>>(spans: I) -> Self {
        Self {
            spans: spans.into_iter().collect(),
        }
    }
}

impl<'a> Extend<Span<'a>> for SpanLine<'a> {
    fn extend<I: IntoIterator<Item = Span<'a>>>(&mut self, spans: I) {
        self.spans.extend(spans);
    }
}

impl<'a> IntoIterator for SpanLine<'a> {
    type Item = Span<'a>;
    type IntoIter = vec::IntoIter<Span<'a>>;

    fn into_iter(self) -> Self::IntoIter {
        self.spans.into_iter()
    }
}

impl<'l, 'a> IntoIterator for &'l SpanLine<'a> {
    type Item = &'l Span<'a>;
    type IntoIter = slice::Iter<'l, Span<'a>>;

    fn into_iter(self) -> Self::IntoIter {
        self.spans.iter()
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::{
        core::termbuf::TermBuf,
        error::Result,
        geom::{Line, Size},
        style::{Color, ResolvedStyle},
    };

    /// The styles and texts of `line`.
    fn pairs<'l>(line: &'l SpanLine<'_>) -> Vec<(&'l str, &'l str)> {
        line.into_iter()
            .map(|span| (&*span.style, &*span.text))
            .collect()
    }

    /// A line of three spans: `abcd` in `a`, `界界` in `b`, and `xy` in `c`,
    /// ten columns in all.
    fn sample() -> SpanLine<'static> {
        [
            Span::new("a", "abcd"),
            Span::new("b", "界界"),
            Span::new("c", "xy"),
        ]
        .into()
    }

    #[test]
    fn a_line_joins_measures_and_iterates_its_spans() {
        let mut line = SpanLine::new();
        assert!(line.is_empty());
        line.push("a", "");
        assert!(line.is_empty(), "a span without text shows nothing");
        line.push("b", String::from("界"));
        line.extend([Span::plain("x")]);
        assert!(!line.is_empty());
        assert_eq!(line.text(), "界x");
        assert_eq!(line.width(), 3);
        assert_eq!(pairs(&line), [("a", ""), ("b", "界"), ("text", "x")]);
        assert_eq!(line.clone().into_iter().collect::<SpanLine<'_>>(), line);
        assert_eq!(SpanLine::from(line.spans().to_vec()), line);
        let one = Span::new("a", "x");
        assert_eq!(SpanLine::from(Some(one.clone())), SpanLine::from(one));
        assert_eq!(SpanLine::from(None::<Span<'_>>), SpanLine::new());
    }

    #[test]
    fn a_line_that_fits_is_unchanged() {
        for truncate in [Truncate::End, Truncate::Start] {
            for width in [10, 11, u32::MAX] {
                assert_eq!(sample().fit(width, truncate), sample());
            }
        }
    }

    #[test]
    fn a_cut_inside_a_span_marks_it_in_its_own_style() {
        assert_eq!(
            pairs(&sample().fit(4, Truncate::End)),
            [("a", "ab"), ("a", " …")]
        );
        assert_eq!(
            pairs(&sample().fit(3, Truncate::Start)),
            [("c", "… "), ("c", "y")]
        );
        // Owned text cuts as borrowed text does.
        let owned: SpanLine<'_> = sample()
            .into_iter()
            .map(|span| Span::new(span.style, span.text.into_owned()))
            .collect();
        for truncate in [Truncate::End, Truncate::Start] {
            for width in 0..10 {
                assert_eq!(
                    owned.clone().fit(width, truncate),
                    sample().fit(width, truncate)
                );
            }
        }
    }

    #[test]
    fn a_cut_on_a_border_marks_the_kept_neighbour() {
        assert_eq!(
            pairs(&sample().fit(6, Truncate::End)),
            [("a", "abcd"), ("a", " …")]
        );
        assert_eq!(
            pairs(&sample().fit(4, Truncate::Start)),
            [("c", "… "), ("c", "xy")]
        );
    }

    #[test]
    fn a_cut_in_a_wide_character_drops_it() {
        // Seven columns leave five, and the second of `界` would be the sixth.
        assert_eq!(
            pairs(&sample().fit(7, Truncate::End)),
            [("a", "abcd"), ("a", " …")]
        );
        assert_eq!(
            pairs(&sample().fit(5, Truncate::Start)),
            [("c", "… "), ("c", "xy")]
        );
    }

    #[test]
    fn a_cut_line_keeps_characters_of_no_width_at_its_ends() {
        // Each character with a width takes two bytes, so a cut that is off by
        // one byte falls inside a character.
        for text in ["\u{feff}ééééé", "ééééé\u{200b}"] {
            for truncate in [Truncate::End, Truncate::Start] {
                for width in 1..=5 {
                    let line = SpanLine::from(Span::new("a", text)).fit(width, truncate);
                    assert_eq!(line.text(), truncate.apply(text, width as usize));
                    assert!(line.width() <= width);
                }
            }
        }
    }

    /// A cut that is off by the length of the first character can fall
    /// between two characters, where it loses text and does not panic.
    #[test]
    fn a_line_cut_after_a_leading_zero_width_space_keeps_its_text() -> Result<()> {
        let line = SpanLine::from(Span::new("a", "\u{200b}abcdef")).fit(5, Truncate::End);
        assert_eq!(pairs(&line), [("a", "\u{200b}abc"), ("a", " …")]);

        let style = ResolvedStyle::new(Color::White, Color::Black, Default::default());
        let mut buf = TermBuf::new(Size::new(5, 1), '.', style)?;
        buf.text(&style, Line::new(0, 0, 5), &line.text())?;
        assert_eq!(buf.screen_text(), "abc …");
        Ok(())
    }

    #[test]
    fn a_width_of_two_or_less_holds_the_marker_alone() {
        for width in [1, 2] {
            assert_eq!(pairs(&sample().fit(width, Truncate::End)), [("a", "…")]);
            assert_eq!(pairs(&sample().fit(width, Truncate::Start)), [("c", "…")]);
        }
        for truncate in [Truncate::End, Truncate::Start] {
            assert_eq!(sample().fit(0, truncate), SpanLine::new());
        }
    }

    #[test]
    fn padding_adds_blanks_up_to_the_width() {
        assert_eq!(
            pairs(&SpanLine::from(Span::new("a", "ab")).pad(4)),
            [("a", "ab"), ("text", "  ")]
        );
        assert_eq!(sample().pad(10), sample());
        assert_eq!(sample().pad(3), sample(), "a wider line is unchanged");
    }

    /// Lines of up to five spans of whole clusters.
    fn lines() -> impl Strategy<Value = SpanLine<'static>> {
        let cluster =
            prop::sample::select(vec!["a", "b", " ", "界", "e\u{301}", "👩\u{200d}💻", "🇦🇺"]);
        let text = prop::collection::vec(cluster, 0..6).prop_map(|clusters| clusters.concat());
        let style = prop::sample::select(vec!["one", "two", "three"]);
        prop::collection::vec((style, text), 0..5).prop_map(|spans| {
            spans
                .into_iter()
                .map(|(style, text)| Span::new(style, text))
                .collect()
        })
    }

    #[test]
    fn icon_spans_pad_fallback_preserve_metadata_and_fit_atomically() {
        let icon = Span::icon("meta", Icon::new("play"), "▶");
        assert_eq!(icon.text, "▶ ");
        assert_eq!(icon.width(), 2);
        assert_eq!(icon.icon.as_ref().map(Icon::name), Some("play"));

        let restyled = icon.clone().with_style("selected/meta");
        assert_eq!(restyled.style, "selected/meta");
        assert_eq!(restyled.icon, icon.icon);

        let line: SpanLine<'_> = [icon.clone(), Span::new("text", "hello")].into();
        assert_eq!(line.width(), 7);

        // Width 4 keeps the whole 2-col icon plus " …" (2 cols).
        let fit4 = line.clone().fit(4, Truncate::End);
        assert_eq!(fit4.width(), 4);
        assert_eq!(fit4.spans().len(), 2);
        assert_eq!(fit4.spans()[0].icon, icon.icon);
        assert_eq!(fit4.spans()[1].text, " …");

        // Width 3 would slice the 2-col icon in half, so the icon is dropped
        // whole.
        let fit3 = line.clone().fit(3, Truncate::End);
        assert!(fit3.width() <= 3);
        assert!(fit3.spans().iter().all(|s| s.icon.is_none()));
        assert_eq!(fit3.text(), "…");

        // Start truncation at the end of a line keeps or drops the icon whole.
        let tail: SpanLine<'_> = [Span::new("text", "hi "), icon.clone()].into();
        let tail4 = tail.clone().fit(4, Truncate::Start);
        assert_eq!(tail4.width(), 4);
        assert_eq!(tail4.spans()[0].text, "… ");
        assert_eq!(tail4.spans()[1].icon, icon.icon);

        let tail3 = tail.fit(3, Truncate::Start);
        assert!(tail3.width() <= 3);
        assert!(tail3.spans().iter().all(|s| s.icon.is_none()));
        assert_eq!(tail3.text(), "…");
    }

    proptest! {
        #[test]
        fn a_cut_line_reads_as_its_cut_text(line in lines(), width in 0u32..24) {
            for truncate in [Truncate::End, Truncate::Start] {
                let fitted = line.clone().fit(width, truncate);
                let text = line.text();
                prop_assert_eq!(fitted.text(), truncate.apply(&text, width as usize));
                prop_assert!(fitted.width() <= width);
                prop_assert_eq!(fitted.pad(width).width(), width);
            }
        }
    }
}
