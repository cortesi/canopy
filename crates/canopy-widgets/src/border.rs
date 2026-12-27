use std::result;

use canopy::{
    ViewContext, Widget, error::Result, layout::Layout, render::Render, runtime::WidgetSemantics,
};

use crate::{
    FrameError, FrameSpec, Track,
    frame_paint::{BoxPaint, describe},
};

/// Defines the set of glyphs used to draw the box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoxGlyphs {
    /// Top-left corner glyph.
    pub topleft: char,
    /// Top-right corner glyph.
    pub topright: char,
    /// Bottom-left corner glyph.
    pub bottomleft: char,
    /// Bottom-right corner glyph.
    pub bottomright: char,
    /// Horizontal border glyph.
    pub horizontal: char,
    /// Vertical border glyph.
    pub vertical: char,
}

impl BoxGlyphs {
    /// Single line thin Unicode box drawing set.
    pub const SINGLE: Self = Self {
        topleft: '┌',
        topright: '┐',
        bottomleft: '└',
        bottomright: '┘',
        horizontal: '─',
        vertical: '│',
    };

    /// Double line Unicode box drawing set.
    pub const DOUBLE: Self = Self {
        topleft: '╔',
        topright: '╗',
        bottomleft: '╚',
        bottomright: '╝',
        horizontal: '═',
        vertical: '║',
    };

    /// Single line thick Unicode box drawing set.
    pub const SINGLE_THICK: Self = Self {
        topleft: '┏',
        topright: '┓',
        bottomleft: '┗',
        bottomright: '┛',
        horizontal: '━',
        vertical: '┃',
    };

    /// Round corner thin Unicode box drawing set.
    pub const ROUND: Self = Self {
        topleft: '╭',
        topright: '╮',
        bottomleft: '╰',
        bottomright: '╯',
        horizontal: '─',
        vertical: '│',
    };

    /// All ASCII, including every junction.
    pub(crate) const ASCII: Self = Self {
        topleft: '+',
        topright: '+',
        bottomleft: '+',
        bottomright: '+',
        horizontal: '-',
        vertical: '|',
    };

    /// A custom glyph set has no implicit cell-edge equivalent.
    pub(crate) fn custom(self) -> bool {
        !matches!(
            self,
            Self::SINGLE | Self::SINGLE_THICK | Self::DOUBLE | Self::ROUND
        )
    }
}

/// A simple box container around its children.
pub struct Border {
    /// Ink, bands and padding.
    spec: FrameSpec,
    /// Custom glyphs chosen through the convenience API.
    force_glyphs: bool,
}

impl Border {
    /// Construct an unfilled square inset in the `frame/inset` style.
    pub fn new() -> Self {
        Self {
            spec: FrameSpec::inset(),
            force_glyphs: false,
        }
    }

    /// Use this frame without owning any scrollbars.
    pub fn from_spec(spec: FrameSpec) -> result::Result<Self, FrameError> {
        spec.validate()?;
        if spec.vertical != Track::Off || spec.horizontal != Track::Off {
            return Err(FrameError::BorderTrack);
        }
        Ok(Self {
            spec,
            force_glyphs: false,
        })
    }

    /// Build a box with a specified glyph set.
    #[must_use]
    pub fn with_glyphs(mut self, glyphs: BoxGlyphs) -> Self {
        self.spec.use_glyphs(glyphs);
        self.force_glyphs = glyphs.custom();
        self
    }

    /// Fill the box with the default fill style.
    #[must_use]
    pub fn with_fill(mut self) -> Self {
        self.spec.fill = Some("fill".to_string());
        self
    }
}

impl Default for Border {
    fn default() -> Self {
        Self::new()
    }
}

impl Widget for Border {
    fn semantics(&self, ctx: &dyn ViewContext) -> Result<WidgetSemantics> {
        Ok(describe(ctx, &self.spec))
    }

    fn render(&mut self, rndr: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        if let Some(frame) = ctx.view().frame {
            BoxPaint::new(&self.spec, frame).paint(rndr)?;
        }
        Ok(())
    }

    fn layout(&self) -> Layout {
        let mut insets = self.spec.insets();
        insets.force_glyphs |= self.force_glyphs;
        Layout::fill().padding(self.spec.padding).frame(insets)
    }
}

#[cfg(test)]
mod tests {
    use canopy::{
        geom::Rect,
        layout::{Edges, FrameInsets, FrameMode},
        testing::harness::Harness,
    };

    use super::*;

    /// The screen of a 6 by 3 harness over `border`.
    fn drawn(border: Border) -> Result<Vec<String>> {
        let mut harness = Harness::builder(border)
            .size(6, 3)
            .frame_mode(FrameMode::Glyphs)
            .build()?;
        harness.render()?;
        Ok(harness.tbuf().lines())
    }

    #[test]
    fn a_border_draws_its_frame_with_its_glyphs() -> Result<()> {
        assert_eq!(drawn(Border::new())?, ["┌────┐", "│    │", "└────┘"]);
        assert_eq!(
            drawn(Border::new().with_glyphs(BoxGlyphs::ROUND))?,
            ["╭────╮", "│    │", "╰────╯"]
        );
        assert_eq!(
            drawn(Border::new().with_glyphs(BoxGlyphs::DOUBLE).with_fill())?,
            ["╔════╗", "║    ║", "╚════╝"]
        );
        Ok(())
    }

    #[test]
    fn clearance_moves_ink_within_the_reserved_cells_without_moving_content() -> Result<()> {
        for (clearance, across, down) in [(0, 1, 1), (64, 4, 4), (128, 8, 8), (u16::MAX, 14, 34)] {
            let mut spec = FrameSpec::outline("border");
            spec.clearance = clearance;
            spec.padding = Edges::symmetric(1, 2);
            let mut harness = Harness::builder(Border::from_spec(spec)?)
                .size(12, 8)
                .frame_mode(FrameMode::Precise)
                .build()?;
            let mut features = harness.canopy.frame_features();
            features.pitch = Some((17, 37));
            harness.canopy.set_frame_features(features);
            harness.render()?;
            let frame = harness
                .canopy
                .with_root_view(|ctx| ctx.view().frame.unwrap());
            assert_eq!(frame.content, Rect::new(3, 2, 6, 4));
            let borders = harness.buf().borders();
            // The default two-pixel line can travel 15 pixels horizontally
            // or 35 vertically. Measure from its inside edge to the body.
            let left = borders.iter().find(|run| run.x == 0 && run.y == 1).unwrap();
            let top = borders.iter().find(|run| run.x == 1 && run.y == 0).unwrap();
            let gap = |offset: u16, travel: u32| travel - (u32::from(offset) * travel + 127) / 256;
            assert_eq!(gap(left.junction.x, 15), across);
            assert_eq!(gap(top.junction.y, 35), down);
        }
        Ok(())
    }

    #[test]
    fn a_border_pads_its_children_by_one_cell() {
        let layout = Border::new().layout();
        assert_eq!(layout.padding, Edges::all(0));
        assert_eq!(
            layout.frame,
            Some(FrameInsets {
                caption_placement: crate::CaptionPlacement::Inline,
                ..FrameInsets::outline()
            })
        );
    }
}
