use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    geom::{LineSegment, Rect},
    layout::Edges,
};

/// How the session paints frames and accepts pointer input.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
    crate::ScriptEnum,
)]
#[serde(rename_all = "snake_case")]
pub enum FrameMode {
    /// Rules occupy text cells when requested or when the terminal lacks
    /// borders.
    Glyphs,
    /// Rules have dedicated cells. Scroll tracks have cell-sized hit targets.
    Gutters,
    /// Rules have dedicated cells. Reports can carry pixel offsets.
    /// The headless default.
    #[default]
    Precise,
}

/// Where a frame puts a non-interactive title.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
    crate::ScriptEnum,
)]
#[serde(rename_all = "snake_case")]
pub enum CaptionPlacement {
    /// Interrupt the top rule with a padded title.
    Inline,
    /// Reserve a row inside the frame, clear of the rule.
    #[default]
    Separate,
}

/// Frame features requested by a widget, independent of the terminal.
///
/// A parent can override the widget's deliberate padding and gap through
/// its layout. The driver reserves these features in addition to that space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameInsets {
    /// Draw the top edge.
    pub top: bool,
    /// Draw the right edge.
    pub right: bool,
    /// Draw the bottom edge.
    pub bottom: bool,
    /// Draw the left edge.
    pub left: bool,
    /// Reserve a title row.
    pub header: bool,
    /// Requested title placement. Controls always get a separate row.
    pub caption_placement: CaptionPlacement,
    /// Preferred width between the side rules for a measured header.
    /// This never forces the frame beyond the available space.
    pub header_width: u32,
    /// The header contains controls that need their own top and bottom
    /// rules, such as a bar of bordered tabs.
    pub bordered_header: bool,
    /// Reserve a label row, shared with a bottom glyph rule.
    pub footer: bool,
    /// Reserve a track along the right side, even before overflow.
    pub vertical: bool,
    /// Reserve a track along the bottom side, even before overflow.
    pub horizontal: bool,
    /// Frame each visible child of a row, sharing adjacent boundaries.
    pub columns: bool,
    /// Keep a custom glyph set without an equivalent edge style.
    pub force_glyphs: bool,
}

impl FrameInsets {
    /// A complete outline with no bands or tracks.
    pub fn outline() -> Self {
        Self {
            top: true,
            right: true,
            bottom: true,
            left: true,
            ..Self::default()
        }
    }

    /// Lay out one frame in the coordinates of `outer`. Mounted widgets
    /// read their settled geometry from [`crate::layout::View::frame`].
    pub fn resolve(self, outer: Rect, padding: Edges, mode: FrameMode) -> FrameLayout {
        self.resolve_row(outer, padding, mode, 1, 0)
    }

    /// Fit a row of like frames to its outer box. Each child keeps a
    /// body cell if possible. The first and last insets surround the row
    /// and internal insets become the gaps between children.
    pub(crate) fn resolve_row(
        mut self,
        outer: Rect,
        padding: Edges,
        mode: FrameMode,
        panes: u32,
        gap: u32,
    ) -> FrameLayout {
        let mode = if self.force_glyphs {
            FrameMode::Glyphs
        } else {
            mode
        };
        // Clip to representable half-open edge coordinates before offsets.
        let outer = Rect {
            w: outer.right() - outer.tl.x,
            h: outer.bottom() - outer.tl.y,
            ..outer
        };
        if outer.is_empty() {
            return FrameLayout {
                mode,
                outer,
                content: outer,
                ..FrameLayout::default()
            };
        }
        let panes = if self.columns { panes.max(1) } else { 1 };
        let (left, right, gap, pad_left, pad_right) = self.fit_width(outer.w, panes, gap, padding);
        let (top, bottom) = self.fit_height(mode, outer.h);
        let (pad_top, pad_bottom) =
            fit_padding(padding.top, padding.bottom, outer.h - 1 - top - bottom);
        let padding = Edges::new(
            top + pad_top,
            right + pad_right,
            bottom + pad_bottom,
            left + pad_left,
        );
        let content = Rect::new(
            outer.tl.x + padding.left,
            outer.tl.y + padding.top,
            outer.w - padding.horizontal(),
            outer.h - padding.vertical(),
        );

        let strip = |y, h| Rect::new(outer.tl.x + left, y, outer.w - left - right, h);
        let mut frame = FrameLayout {
            mode,
            caption_placement: self.caption_placement,
            outer,
            content,
            padding,
            gap,
            top: self.top,
            right: self.right,
            bottom: self.bottom,
            left: self.left,
            ..FrameLayout::default()
        };
        let glyphs = mode == FrameMode::Glyphs;
        if self.header {
            let rim = u32::from(self.top && self.caption_placement == CaptionPlacement::Separate);
            frame.header = strip(outer.tl.y + rim, top - rim);
        }
        if self.footer {
            let rim = u32::from(!glyphs && (self.bottom || self.horizontal));
            frame.footer = strip(outer.bottom() - 1 - rim, 1);
        }
        if self.vertical {
            frame.vertical = Rect::new(
                outer.right() - 1,
                outer.tl.y + top,
                1,
                outer.h - top - bottom,
            );
        }
        if self.horizontal {
            frame.horizontal = strip(outer.bottom() - 1 - u32::from(glyphs && self.footer), 1);
        }
        frame
    }

    /// Resolve the horizontal slots and the padding available to each pane.
    /// A host gap separates boxes, so both adjacent sides then need room.
    fn fit_width(
        &mut self,
        width: u32,
        panes: u32,
        gap: u32,
        padding: Edges,
    ) -> (u32, u32, u32, u32, u32) {
        let mut left = u32::from(self.left);
        let mut right = u32::from(self.right || self.vertical);
        let available = width.saturating_sub(panes);
        let gaps = panes - 1;
        let shared_cost = |left: u32, right: u32| {
            (left + right).saturating_add(gaps.saturating_mul(left.max(right)))
        };
        if shared_cost(left, right) > available {
            self.vertical = false;
            right = u32::from(self.right);
        }
        if shared_cost(left, right) > available {
            self.left = false;
            self.right = false;
            left = 0;
            right = 0;
        }

        let separate = available.saturating_sub(panes.saturating_mul(left + right));
        let space = gap.min(separate.checked_div(gaps).unwrap_or(0));
        let between = if space > 0 {
            left + right + space
        } else {
            left.max(right)
        };
        let room = (available - left - right - gaps * between) / panes;
        let (pad_left, pad_right) = fit_padding(padding.left, padding.right, room);
        let gap = if self.columns {
            between + pad_left + pad_right
        } else {
            gap
        };
        (left, right, gap, pad_left, pad_right)
    }

    /// An inline caption costs no extra row. Control headers stay separate
    /// even after losing their own rules. A footer never shares a track.
    fn fit_height(&mut self, mode: FrameMode, height: u32) -> (u32, u32) {
        if !self.header || !self.top || self.bordered_header {
            self.caption_placement = CaptionPlacement::Separate;
        }
        let glyphs = mode == FrameMode::Glyphs;
        let rows = |spec: &Self| {
            let top = u32::from(spec.top)
                + u32::from(spec.header && spec.caption_placement == CaptionPlacement::Separate)
                + 2 * u32::from(spec.header && spec.bordered_header);
            let bottom = u32::from(spec.horizontal || spec.bottom && !(glyphs && spec.footer))
                + u32::from(spec.footer);
            (top, bottom)
        };
        let fits = |spec: &Self| {
            let (top, bottom) = rows(spec);
            top + bottom < height
        };
        if !fits(self) {
            self.footer = false;
        }
        if !fits(self) {
            self.bordered_header = false;
        }
        if !fits(self) && self.caption_placement == CaptionPlacement::Separate {
            self.header = false;
        }
        if !fits(self) {
            self.horizontal = false;
        }
        if !fits(self) {
            self.top = false;
            self.bottom = false;
            self.caption_placement = CaptionPlacement::Separate;
            self.header &= height > 1;
        }
        rows(self)
    }
}

/// Keep opposite pads balanced under pressure, returning any unused
/// allowance on one side to the other.
fn fit_padding(start: u32, end: u32, room: u32) -> (u32, u32) {
    let start = start.min(room.div_ceil(2).max(room.saturating_sub(end)));
    (start, end.min(room - start))
}

/// The frame and all its slots in outer-local coordinates on a view.
/// Absent bands and tracks are empty rectangles. Track rectangles
/// identify the dedicated cells on each edge in all modes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameLayout {
    /// The mode after applying the widget's glyph fallback.
    pub mode: FrameMode,
    /// The entire box, including its perimeter.
    pub outer: Rect,
    /// The body after reservations and deliberate padding.
    pub content: Rect,
    /// Header cells clear of vertical tracks and sides.
    pub header: Rect,
    /// Effective placement after fitting rules, controls and tracks.
    pub caption_placement: CaptionPlacement,
    /// Footer cells clear of vertical tracks and sides.
    pub footer: Rect,
    /// Cells supporting the vertical track.
    pub vertical: Rect,
    /// Cells supporting the horizontal track.
    pub horizontal: Rect,
    /// Whether to paint the top side.
    pub top: bool,
    /// Whether to paint the right side.
    pub right: bool,
    /// Whether to paint the bottom side.
    pub bottom: bool,
    /// Whether to paint the left side.
    pub left: bool,
    /// Total resolved insets, including deliberate padding.
    pub padding: Edges,
    /// Space between child bodies, including both pads and any divider.
    pub gap: u32,
}

impl FrameLayout {
    /// Move the body to its anchored place without moving any frame slot.
    /// A previous pass's inset may exceed the room left after a resize.
    pub(crate) fn apply_anchor(&mut self, inset: Edges) {
        let left = inset.left.min(self.content.w);
        let top = inset.top.min(self.content.h);
        let right = inset.right.min(self.content.w - left);
        let bottom = inset.bottom.min(self.content.h - top);
        self.content.tl.x += left;
        self.content.tl.y += top;
        self.content.w -= left + right;
        self.content.h -= top + bottom;
        self.padding.left += left;
        self.padding.top += top;
        self.padding.right += right;
        self.padding.bottom += bottom;
    }

    /// Half-open intervals along the top, right, bottom and left edges.
    /// The perpendicular coordinate is the corresponding edge of `outer`.
    pub fn edges(&self) -> [Option<LineSegment>; 4] {
        let across = self.outer.hextent();
        let down = self.outer.vextent();
        [
            self.top.then_some(across),
            self.right.then_some(down),
            self.bottom.then_some(across),
            self.left.then_some(down),
        ]
    }

    /// Project this row's aligned bands and tracks onto a child's body.
    /// Supply the child's outer rectangle in the row's outer coordinates.
    #[must_use]
    pub fn pane(&self, body: Rect) -> Self {
        let Some(body) = body.intersect(self.content).filter(|body| !body.is_empty()) else {
            return Self {
                mode: self.mode,
                ..Self::default()
            };
        };
        let mut pane = *self;
        pane.content.tl.x = body.tl.x;
        pane.content.w = body.w;
        pane.outer.tl.x = body.tl.x - self.padding.left;
        pane.outer.w = body.w + self.padding.horizontal();
        for strip in [&mut pane.header, &mut pane.footer, &mut pane.horizontal] {
            if !strip.is_empty() {
                strip.tl.x = pane.outer.tl.x + (strip.tl.x - self.outer.tl.x);
                strip.w = pane.outer.w - (self.outer.w - strip.w);
            }
        }
        if !pane.vertical.is_empty() {
            pane.vertical.tl.x = pane.outer.right() - 1;
        }
        pane
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tracked() -> FrameInsets {
        FrameInsets {
            vertical: true,
            horizontal: true,
            header: true,
            ..FrameInsets::outline()
        }
    }

    #[test]
    fn dialog_tracks_share_rules_and_use_the_footer_edge() {
        let outer = Rect::new(7, 2, 30, 9);
        for mode in [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise] {
            let padding = Edges::symmetric(1, 2);
            let frame = tracked().resolve(outer, padding, mode);
            let expected = Rect::new(10, 5, 24, 4);
            assert_eq!(frame.caption_placement, CaptionPlacement::Separate);
            assert_eq!(frame.header.tl.y, outer.tl.y + 1);
            assert_eq!(frame.content, expected);
            assert_eq!(frame.header.w, expected.w + 4);
            let both = FrameInsets {
                footer: true,
                ..tracked()
            }
            .resolve(outer, padding, mode);
            if mode == FrameMode::Glyphs {
                assert_eq!(both.horizontal.bottom(), both.footer.tl.y);
                assert_eq!(both.footer.bottom(), outer.bottom());
            } else {
                assert_eq!(both.header.tl.y, outer.tl.y + 1);
                assert_eq!(both.footer.bottom(), both.horizontal.tl.y);
                assert_eq!(both.horizontal.bottom(), outer.bottom());
            }
            assert_eq!(both.content.h, expected.h - 1);
            assert_eq!(both.vertical.tl.y, both.header.bottom());
            assert!(both.vertical.intersect(both.horizontal).is_none());
        }
    }

    #[test]
    fn inline_titles_share_the_rule_until_it_disappears() {
        let insets = FrameInsets {
            caption_placement: CaptionPlacement::Inline,
            ..tracked()
        };
        for mode in [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise] {
            for h in 1..=5 {
                let outer = Rect::new(2, 3, 18, h);
                let frame = insets.resolve(outer, Edges::default(), mode);
                assert_eq!(frame.caption_placement == CaptionPlacement::Inline, h >= 3);
                assert_eq!(frame.header.is_empty(), h == 1);
                assert_eq!(frame.top, h >= 3);
                assert_eq!(frame.bottom, h >= 3);
                if h > 1 {
                    assert_eq!(frame.header, Rect::new(3, 3, 16, 1));
                    assert_eq!(frame.content.tl.y, 4);
                    assert_eq!(frame.vertical.tl.y, frame.header.bottom());
                }
                assert!(frame.header.intersect(frame.horizontal).is_none());
                assert!(!frame.content.is_empty());
            }
            let open = FrameInsets {
                top: false,
                ..insets
            }
            .resolve(Rect::new(0, 0, 18, 5), Edges::default(), mode);
            assert_eq!(open.caption_placement, CaptionPlacement::Separate);
            assert_eq!(open.header, Rect::new(1, 0, 16, 1));
            assert_eq!(open.content.tl.y, 1);
        }
    }

    #[test]
    fn narrow_boxes_drop_opposite_rules_together_and_keep_a_body_cell() {
        for mode in [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise] {
            for width in 1..7 {
                for height in 1..7 {
                    let outer = Rect::new(2, 4, width, height);
                    let frame = FrameInsets {
                        footer: true,
                        ..tracked()
                    }
                    .resolve(outer, Edges::all(u32::MAX), mode);
                    assert!(!frame.content.is_empty());
                    assert!(outer.contains_rect(frame.content));
                    assert_eq!(frame.left, width >= 3);
                    assert_eq!(frame.left, frame.right);
                    assert_eq!(frame.top, height >= 3);
                    assert_eq!(frame.top, frame.bottom);
                    assert_eq!(
                        frame.edges(),
                        [
                            (height >= 3).then_some(outer.hextent()),
                            (width >= 3).then_some(outer.vextent()),
                            (height >= 3).then_some(outer.hextent()),
                            (width >= 3).then_some(outer.vextent())
                        ]
                    );
                    for strip in [frame.horizontal, frame.vertical, frame.header, frame.footer] {
                        assert!(frame.content.intersect(strip).is_none());
                    }
                }
            }
        }
        let empty = tracked().resolve(
            Rect::new(u32::MAX, 1, 2, 2),
            Edges::default(),
            FrameMode::Precise,
        );
        assert_eq!(empty.edges(), [None; 4]);
        assert!(empty.horizontal.is_empty());
    }

    #[test]
    fn pane_cost_includes_both_pads_and_only_shares_adjacent_sides() {
        let insets = FrameInsets {
            columns: true,
            ..tracked()
        };
        for mode in [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise] {
            let outer = Rect::new(0, 0, 60, 10);
            let pad = Edges::new(0, 2, 0, 1);
            let row = insets.resolve_row(outer, pad, mode, 3, 0);
            assert_eq!(row.content.w - 2 * row.gap, 60 - 4 - 9);
            assert_eq!(row.gap, 1 + 3);
            let pane = row.pane(Rect::new(row.content.tl.x + 10 + row.gap, 1, 10, 5));
            assert_eq!(pane.content.w, 10);
            assert_eq!(pane.outer.w, 10 + row.padding.horizontal());
            assert_eq!(pane.vertical.right(), pane.outer.right());
            assert_eq!(pane.header.w, 13);
            let separate = insets.resolve_row(outer, pad, mode, 3, 2);
            assert_eq!(separate.gap, separate.padding.horizontal() + 2);
            assert!(separate.pane(Rect::ZERO).outer.is_empty());
        }
    }

    #[test]
    fn three_panes_share_one_support_column_at_each_divider() {
        let insets = FrameInsets {
            columns: true,
            vertical: true,
            ..FrameInsets::outline()
        };
        for mode in [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise] {
            let row = insets.resolve_row(Rect::new(0, 0, 80, 24), Edges::default(), mode, 3, 0);
            assert_eq!(row.gap, 1);
            assert_eq!(row.content.w - 2 * row.gap, 76);
            let first = row.pane(Rect::new(1, 1, 25, 22));
            let second = row.pane(Rect::new(27, 1, 26, 22));
            assert_eq!(first.vertical, Rect::new(26, 1, 1, 22));
            assert_eq!(first.outer.right(), second.outer.tl.x + 1);
            assert_eq!(first.vertical.tl.x, second.outer.tl.x);
        }
    }

    #[test]
    fn control_glyph_fallback_is_local_and_bordered_headers_have_their_own_rules() {
        let tabs = FrameInsets {
            header: true,
            bordered_header: true,
            ..FrameInsets::default()
        };
        let outer = Rect::new(0, 0, 12, 6);
        let padding = Edges::default();
        for mode in [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise] {
            assert_eq!(tabs.resolve(outer, padding, mode).header.h, 3);
            let framed = FrameInsets {
                caption_placement: CaptionPlacement::Inline,
                top: true,
                ..tabs
            };
            for (h, rows) in [(5, 3), (4, 1), (3, 1)] {
                let compact = framed.resolve(Rect { h, ..outer }, padding, mode);
                assert_eq!(compact.caption_placement, CaptionPlacement::Separate);
                assert_eq!(compact.header, Rect::new(0, 1, 12, rows));
                assert_eq!(compact.content.h, h - rows - 1);
            }
            for h in [2, 3] {
                let compact = tabs.resolve(Rect { h, ..outer }, padding, mode);
                assert_eq!(compact.header.h, 1);
                assert_eq!(compact.content.h, h - 1);
            }
        }
        let custom = FrameInsets {
            force_glyphs: true,
            ..tabs
        };
        assert_eq!(
            custom.resolve(outer, padding, FrameMode::Gutters),
            tabs.resolve(outer, padding, FrameMode::Glyphs)
        );
    }
}
