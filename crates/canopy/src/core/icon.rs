//! Native image icon descriptors, session defaults, and provider trait.
//!
//! Core `canopy` stays free of SVG or font rasterizers: widgets describe icons
//! with [`Icon`], and an optional [`IconProvider`] (such as `canopy-icons`)
//! supplies rasterized RGBA buffers on demand. When Kitty `U=1` placeholders
//! are unavailable, icons are disabled, or no provider resolves an icon name,
//! Canopy automatically paints the icon's plain-text fallback.

use std::{borrow::Cow, sync::Arc};

use crate::render::GraphicId;

/// Default stroke width in tenths of an SVG unit (`20` = `2.0`).
pub const DEFAULT_STROKE_TENTHS: u8 = 20;
/// Minimum allowed stroke width in tenths of an SVG unit (`5` = `0.5`).
pub const MIN_STROKE_TENTHS: u8 = 5;
/// Maximum allowed stroke width in tenths of an SVG unit (`40` = `4.0`).
pub const MAX_STROKE_TENTHS: u8 = 40;

/// Default optical icon scale within its cell box, as a percentage (`78%`).
pub const DEFAULT_SCALE_PERCENT: u8 = 78;
/// Minimum optical scale percentage.
pub const MIN_SCALE_PERCENT: u8 = 25;
/// Maximum optical scale percentage.
pub const MAX_SCALE_PERCENT: u8 = 100;

/// Horizontal alignment of an icon inside its cell box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum IconAlign {
    /// Optically left-aligned within the box so a 2-cell icon leaves subtle
    /// trailing breathing room before following text.
    #[default]
    Start,
    /// Centered horizontally within the cell box.
    Center,
    /// Optically right-aligned within the cell box.
    End,
}

/// Session-wide defaults for icon rasterization.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct IconStyle {
    /// Stroke width in tenths of an SVG unit (`5..=40`, default `20` = `2.0`).
    stroke_tenths: u8,
    /// Optical scale inside the icon square (`25..=100`, default `78`).
    scale_percent: u8,
    /// Default horizontal alignment within the icon's cell box.
    align: IconAlign,
}

impl Default for IconStyle {
    fn default() -> Self {
        Self {
            stroke_tenths: DEFAULT_STROKE_TENTHS,
            scale_percent: DEFAULT_SCALE_PERCENT,
            align: IconAlign::Start,
        }
    }
}

impl IconStyle {
    /// Construct session defaults with standard Lucide metrics.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            stroke_tenths: DEFAULT_STROKE_TENTHS,
            scale_percent: DEFAULT_SCALE_PERCENT,
            align: IconAlign::Start,
        }
    }

    /// Return the default stroke width in tenths of an SVG unit (`5..=40`).
    #[must_use]
    pub const fn stroke_tenths(self) -> u8 {
        self.stroke_tenths
    }

    /// Return the default optical scale percentage (`25..=100`).
    #[must_use]
    pub const fn scale_percent(self) -> u8 {
        self.scale_percent
    }

    /// Return the default horizontal alignment.
    #[must_use]
    pub const fn align(self) -> IconAlign {
        self.align
    }

    /// Set the default stroke width in tenths of an SVG unit, clamped to
    /// `5..=40`.
    #[must_use]
    pub const fn with_stroke_tenths(mut self, tenths: u8) -> Self {
        self.stroke_tenths = clamp_u8(tenths, MIN_STROKE_TENTHS, MAX_STROKE_TENTHS);
        self
    }

    /// Set the default optical scale percentage, clamped to `25..=100`.
    #[must_use]
    pub const fn with_scale_percent(mut self, percent: u8) -> Self {
        self.scale_percent = clamp_u8(percent, MIN_SCALE_PERCENT, MAX_SCALE_PERCENT);
        self
    }

    /// Set the default horizontal alignment.
    #[must_use]
    pub const fn with_align(mut self, align: IconAlign) -> Self {
        self.align = align;
        self
    }
}

/// Lightweight descriptor for an inline image icon.
///
/// When attached to a [`crate::text::Span`], `Span.text` holds the single
/// authoritative plain-text fallback string.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Icon<'a> {
    /// Canonical icon name (for example `"play"`, `"pause"`, `"volume-2"`).
    name: Cow<'a, str>,
    /// Horizontal cell footprint (`1` or `2`, defaulting to `2`).
    cols: u8,
    /// Optional per-icon stroke width override in tenths (`5..=40`).
    stroke_tenths: Option<u8>,
    /// Optional per-icon optical scale override (`25..=100`).
    scale_percent: Option<u8>,
    /// Optional per-icon alignment override.
    align: Option<IconAlign>,
    /// Render closed stroked shapes as solid filled shapes when supported.
    filled: bool,
}

impl<'a> Icon<'a> {
    /// Construct a 2-cell icon named `name` using session defaults.
    #[must_use]
    pub fn new(name: impl Into<Cow<'a, str>>) -> Self {
        Self {
            name: name.into(),
            cols: 2,
            stroke_tenths: None,
            scale_percent: None,
            align: None,
            filled: false,
        }
    }

    /// Return the canonical icon name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Return the horizontal cell footprint (`1` or `2`).
    #[must_use]
    pub const fn cols(&self) -> u8 {
        self.cols
    }

    /// Return the per-icon stroke width override in tenths, if set.
    #[must_use]
    pub const fn stroke_tenths(&self) -> Option<u8> {
        self.stroke_tenths
    }

    /// Return the per-icon optical scale percentage override, if set.
    #[must_use]
    pub const fn scale_percent(&self) -> Option<u8> {
        self.scale_percent
    }

    /// Return the per-icon alignment override, if set.
    #[must_use]
    pub const fn align(&self) -> Option<IconAlign> {
        self.align
    }

    /// Return whether closed stroked shapes should be filled.
    #[must_use]
    pub const fn is_filled(&self) -> bool {
        self.filled
    }

    /// Set the horizontal cell footprint, clamped to `1..=2`.
    #[must_use]
    pub const fn with_cols(mut self, cols: u8) -> Self {
        self.cols = clamp_u8(cols, 1, 2);
        self
    }

    /// Override the stroke width in tenths of an SVG unit, clamped to `5..=40`.
    #[must_use]
    pub const fn with_stroke_tenths(mut self, tenths: u8) -> Self {
        self.stroke_tenths = Some(clamp_u8(tenths, MIN_STROKE_TENTHS, MAX_STROKE_TENTHS));
        self
    }

    /// Override the optical scale percentage, clamped to `25..=100`.
    #[must_use]
    pub const fn with_scale_percent(mut self, percent: u8) -> Self {
        self.scale_percent = Some(clamp_u8(percent, MIN_SCALE_PERCENT, MAX_SCALE_PERCENT));
        self
    }

    /// Override the horizontal alignment within the cell box.
    #[must_use]
    pub const fn with_align(mut self, align: IconAlign) -> Self {
        self.align = Some(align);
        self
    }

    /// Request filled rendering for closed-shape icons such as `play` or
    /// `pause`. Open-path icons such as `volume-*` should leave this `false`.
    #[must_use]
    pub const fn with_filled(mut self, filled: bool) -> Self {
        self.filled = filled;
        self
    }

    /// Convert any borrowed icon name into an owned `'static` icon.
    #[must_use]
    pub fn into_owned(self) -> Icon<'static> {
        Icon {
            name: Cow::Owned(self.name.into_owned()),
            cols: self.cols,
            stroke_tenths: self.stroke_tenths,
            scale_percent: self.scale_percent,
            align: self.align,
            filled: self.filled,
        }
    }
}

/// Fully resolved rasterization request passed from Canopy to an
/// [`IconProvider`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct IconRequest<'a> {
    /// Canonical icon name to resolve.
    pub name: &'a str,
    /// Resolved resting foreground tint as `(r, g, b)`.
    pub fg: (u8, u8, u8),
    /// Horizontal cell footprint (`1` or `2`).
    pub cols: u8,
    /// Raw terminal cell pixel dimensions reported by the backend, if known.
    pub cell_pixels: Option<(u16, u16)>,
    /// Effective stroke width in tenths of an SVG unit (`5..=40`).
    pub stroke_tenths: u8,
    /// Effective optical scale percentage (`25..=100`).
    pub scale_percent: u8,
    /// Effective horizontal alignment inside the icon box.
    pub align: IconAlign,
    /// Whether closed shapes should be filled.
    pub filled: bool,
}

/// A rasterized icon image returned by an [`IconProvider`].
#[derive(Clone, Debug)]
pub struct IconRaster {
    /// Stable 24-bit Kitty image ID for this raster variant.
    pub id: GraphicId,
    /// Monotonic revision bumped if the pixel buffer for `id` ever changes.
    pub revision: u64,
    /// Raster width in pixels.
    pub width: u32,
    /// Raster height in pixels.
    pub height: u32,
    /// Unassociated-alpha RGBA8 pixels (`width * height * 4` bytes).
    pub rgba: Arc<Vec<u8>>,
}

impl IconRaster {
    /// Return whether the raster has positive dimensions matching `rgba.len()`.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        if self.width == 0 || self.height == 0 {
            return false;
        }
        let expected = usize::try_from(self.width)
            .ok()
            .and_then(|w| {
                usize::try_from(self.height)
                    .ok()
                    .and_then(|h| w.checked_mul(h))
            })
            .and_then(|px| px.checked_mul(4));
        expected == Some(self.rgba.len())
    }
}

/// Supplies rasterized native Kitty icon images to Canopy during rendering.
pub trait IconProvider: Send {
    /// Called once at the start of each frame render pass before any widgets
    /// resolve icons.
    fn begin_frame(&mut self) {}

    /// Resolve `request` into a rasterized icon, or return `None` to fall back
    /// to the icon's plain-text representation.
    fn resolve(&mut self, request: IconRequest<'_>) -> Option<IconRaster>;
}

/// Clamp `value` into `[min, max]` in a `const` context.
const fn clamp_u8(value: u8, min: u8, max: u8) -> u8 {
    if value < min {
        min
    } else if value > max {
        max
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_and_style_clamp_bounds() {
        let style = IconStyle::new()
            .with_stroke_tenths(1)
            .with_scale_percent(200)
            .with_align(IconAlign::Center);
        assert_eq!(style.stroke_tenths(), MIN_STROKE_TENTHS);
        assert_eq!(style.scale_percent(), MAX_SCALE_PERCENT);
        assert_eq!(style.align(), IconAlign::Center);

        let icon = Icon::new("play")
            .with_cols(0)
            .with_stroke_tenths(99)
            .with_scale_percent(5)
            .with_filled(true);
        assert_eq!(icon.cols(), 1);
        assert_eq!(icon.stroke_tenths(), Some(MAX_STROKE_TENTHS));
        assert_eq!(icon.scale_percent(), Some(MIN_SCALE_PERCENT));
        assert!(icon.is_filled());
    }

    #[test]
    fn icon_raster_validates_buffer_size() {
        let id = GraphicId::allocate();
        let valid = IconRaster {
            id,
            revision: 1,
            width: 2,
            height: 2,
            rgba: Arc::new(vec![0; 16]),
        };
        assert!(valid.is_valid());

        let short = IconRaster {
            rgba: Arc::new(vec![0; 12]),
            ..valid
        };
        assert!(!short.is_valid());

        let zero = IconRaster {
            width: 0,
            rgba: Arc::new(Vec::new()),
            ..valid
        };
        assert!(!zero.is_valid());
    }
}
