//! Native Kitty SVG icon rendering, bundled Lucide pack, user directory
//! overrides, and a two-level bounded LRU [`IconCache`] for Canopy.
//!
//! `canopy-icons` implements [`canopy::icon::IconProvider`] using `resvg` with
//! no text or system-font features (so `<text>` elements inside custom icon
//! SVGs do not render) and refuses both linked and embedded external images.
//!
//! # Icon sources
//!
//! - [`LucideIconSet`] bundles the pinned Lucide SVG library (ISC + Feather MIT
//!   license, see `assets/LUCIDE_LICENSE`) as a single deflate-compressed table
//!   supporting live customizable `stroke_width`.
//! - [`SvgDirIconSet`] pre-loads bounded `.svg` files from a user directory
//!   outside render passes.
//! - [`LayeredIconSet`] searches multiple sources in priority order, falling
//!   through cleanly when a higher-priority source lacks an icon or contains an
//!   unparseable SVG.

/// Bounded two-level LRU cache implementing [`canopy::icon::IconProvider`].
mod cache;
/// Bundled Lucide SVG icon library.
mod lucide;
/// Hardened SVG rasterizer and alpha-mask tinter.
mod raster;
/// Composable icon source trait and layered lookup.
mod source;
/// Bounded pre-loaded user `.svg` directory icon set.
mod svg_dir;

pub use cache::{IconCache, IconCacheConfig};
pub use lucide::LucideIconSet;
pub use source::{IconAsset, IconSource, LayeredIconSet, is_valid_icon_name};
pub use svg_dir::{SvgDirError, SvgDirIconSet, SvgDirLimits};
