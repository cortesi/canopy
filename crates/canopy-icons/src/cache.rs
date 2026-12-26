//! Two-level bounded LRU [`IconCache`] implementing [`IconProvider`].

use std::{
    borrow::Borrow,
    collections::HashMap,
    hash::{Hash, Hasher},
    sync::Arc,
};

use canopy::{
    icon::{IconAlign, IconProvider, IconRaster, IconRequest},
    render::GraphicId,
};

use crate::{
    lucide::LucideIconSet,
    raster::{AlphaMask, CanvasSize, rasterize_raw_svg, rasterize_stroked_inner},
    source::{IconAsset, IconSource, is_valid_icon_name},
};

/// Default maximum number of tinted raster entries retained in memory.
pub const DEFAULT_MAX_ENTRIES: usize = 256;
/// Default maximum decoded RGBA bytes retained across tinted raster entries
/// (`4 MiB`).
pub const DEFAULT_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Default maximum number of monochrome alpha masks retained in memory.
pub const DEFAULT_MAX_MASKS: usize = 256;
/// Default maximum number of cached negative misses.
pub const DEFAULT_MAX_MISSES: usize = 256;

/// Capacity bounds for [`IconCache`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IconCacheConfig {
    /// Maximum tinted raster entries (`GraphicId` variants).
    pub max_entries: usize,
    /// Maximum decoded RGBA bytes across tinted raster entries.
    pub max_bytes: usize,
    /// Maximum monochrome alpha masks cached across foreground colors.
    pub max_masks: usize,
    /// Maximum negative misses cached to avoid retrying unknown/corrupt icons.
    pub max_misses: usize,
}

impl Default for IconCacheConfig {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_ENTRIES,
            max_bytes: DEFAULT_MAX_BYTES,
            max_masks: DEFAULT_MAX_MASKS,
            max_misses: DEFAULT_MAX_MISSES,
        }
    }
}

/// Key for a monochrome alpha mask independent of foreground color.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct MaskKey {
    /// Canonical icon name.
    name: String,
    /// Effective stroke width in tenths.
    stroke_tenths: u8,
    /// Effective optical scale percentage.
    scale_percent: u8,
    /// Horizontal alignment.
    align: IconAlign,
    /// Fill flag.
    filled: bool,
    /// Horizontal cell footprint.
    cols: u8,
    /// Physical canvas size.
    canvas: CanvasSize,
}

/// Borrowed lookup key for [`MaskKey`] that performs zero heap allocations on
/// cache hits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct MaskLookup<'a> {
    /// Canonical icon name.
    name: &'a str,
    /// Effective stroke width in tenths.
    stroke_tenths: u8,
    /// Effective optical scale percentage.
    scale_percent: u8,
    /// Horizontal alignment.
    align: IconAlign,
    /// Fill flag.
    filled: bool,
    /// Horizontal cell footprint.
    cols: u8,
    /// Physical canvas size.
    canvas: CanvasSize,
}

/// Trait enabling zero-allocation `HashMap` lookups with borrowed keys.
trait MaskKeyView {
    /// Return a borrowed view of the mask key fields.
    fn view(&self) -> MaskLookup<'_>;
}

impl MaskKeyView for MaskKey {
    fn view(&self) -> MaskLookup<'_> {
        MaskLookup {
            name: self.name.as_str(),
            stroke_tenths: self.stroke_tenths,
            scale_percent: self.scale_percent,
            align: self.align,
            filled: self.filled,
            cols: self.cols,
            canvas: self.canvas,
        }
    }
}

impl MaskKeyView for MaskLookup<'_> {
    fn view(&self) -> MaskLookup<'_> {
        *self
    }
}

impl<'a> Borrow<dyn MaskKeyView + 'a> for MaskKey {
    fn borrow(&self) -> &(dyn MaskKeyView + 'a) {
        self
    }
}

impl PartialEq for dyn MaskKeyView + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.view() == other.view()
    }
}

impl Eq for dyn MaskKeyView + '_ {}

impl Hash for dyn MaskKeyView + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.view().hash(state);
    }
}

/// Key for a tinted rasterized `GraphicId` variant.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct RasterKey {
    /// Geometry and stroke parameters.
    mask: MaskKey,
    /// Resolved foreground RGB color.
    fg: (u8, u8, u8),
}

/// Borrowed lookup key for [`RasterKey`] avoiding `String` allocation on hits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct RasterLookup<'a> {
    /// Geometry and stroke parameters.
    mask: MaskLookup<'a>,
    /// Resolved foreground RGB color.
    fg: (u8, u8, u8),
}

/// Trait enabling zero-allocation `HashMap` lookups for [`RasterKey`].
trait RasterKeyView {
    /// Return a borrowed view of the raster key fields.
    fn view(&self) -> RasterLookup<'_>;
}

impl RasterKeyView for RasterKey {
    fn view(&self) -> RasterLookup<'_> {
        RasterLookup {
            mask: self.mask.view(),
            fg: self.fg,
        }
    }
}

impl RasterKeyView for RasterLookup<'_> {
    fn view(&self) -> RasterLookup<'_> {
        *self
    }
}

impl<'a> Borrow<dyn RasterKeyView + 'a> for RasterKey {
    fn borrow(&self) -> &(dyn RasterKeyView + 'a) {
        self
    }
}

impl PartialEq for dyn RasterKeyView + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.view() == other.view()
    }
}

impl Eq for dyn RasterKeyView + '_ {}

impl Hash for dyn RasterKeyView + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.view().hash(state);
    }
}

/// Cached alpha mask entry with LRU recency stamp.
struct MaskEntry {
    /// Reusable monochrome coverage mask.
    mask: AlphaMask,
    /// Monotonic use counter for LRU eviction.
    last_use: u64,
}

/// Cached tinted raster entry with frame-epoch eviction protection.
struct RasterEntry {
    /// Stable Kitty graphic raster payload.
    raster: IconRaster,
    /// Frame epoch when this entry was last used (protects same-frame hits).
    last_frame: u64,
    /// Monotonic use counter for LRU eviction.
    last_use: u64,
}

/// Bounded, Retina-aware SVG icon cache implementing [`IconProvider`].
///
/// Splits caching into two levels:
/// 1. Monochrome alpha masks reused across foreground colors without reparsing.
/// 2. Tinted RGBA [`IconRaster`]s with stable [`GraphicId`]s, bounded by both
///    entry count and decoded byte budget, with same-frame eviction protection
///    driven by [`IconProvider::begin_frame`].
pub struct IconCache {
    /// Underlying vector source (for example a [`crate::LayeredIconSet`]).
    source: Box<dyn IconSource>,
    /// Configured capacity bounds.
    config: IconCacheConfig,
    /// Cached monochrome alpha masks.
    masks: HashMap<MaskKey, MaskEntry>,
    /// Cached tinted rasters with stable Kitty IDs.
    rasters: HashMap<RasterKey, RasterEntry>,
    /// Total RGBA bytes currently held across `self.rasters`.
    raster_bytes: usize,
    /// Negative cache of unknown or unrasterizable icon names (`name ->
    /// use_seq`).
    misses: HashMap<String, u64>,
    /// Incremented once per frame in [`IconProvider::begin_frame`].
    frame_epoch: u64,
    /// Monotonic LRU access counter.
    use_seq: u64,
}

impl IconCache {
    /// Construct a cache backed by the bundled [`LucideIconSet`] with default
    /// bounds.
    #[must_use]
    pub fn lucide() -> Self {
        Self::new(LucideIconSet::new())
    }

    /// Construct a cache backed by `source` with default bounds.
    #[must_use]
    pub fn new(source: impl IconSource + 'static) -> Self {
        Self::with_config(Box::new(source), IconCacheConfig::default())
    }

    /// Construct a cache backed by a boxed `source` and explicit `config`.
    #[must_use]
    pub fn with_config(source: Box<dyn IconSource>, config: IconCacheConfig) -> Self {
        Self {
            source,
            config,
            masks: HashMap::new(),
            rasters: HashMap::new(),
            raster_bytes: 0,
            misses: HashMap::new(),
            frame_epoch: 1,
            use_seq: 0,
        }
    }

    /// Return the number of tinted raster entries currently cached.
    #[must_use]
    pub fn raster_count(&self) -> usize {
        self.rasters.len()
    }

    /// Return total decoded RGBA bytes held by cached rasters.
    #[must_use]
    pub const fn raster_bytes(&self) -> usize {
        self.raster_bytes
    }

    /// Return the number of cached monochrome alpha masks.
    #[must_use]
    pub fn mask_count(&self) -> usize {
        self.masks.len()
    }

    /// Return the number of cached negative misses.
    #[must_use]
    pub fn miss_count(&self) -> usize {
        self.misses.len()
    }

    /// Advance the monotonic LRU stamp and return it.
    fn next_use(&mut self) -> u64 {
        self.use_seq = self.use_seq.saturating_add(1);
        self.use_seq
    }

    /// Evict least-recently-used rasters from earlier frames until entry count
    /// and byte budget are within configured bounds.
    fn evict_rasters(&mut self) {
        let max_entries = self.config.max_entries.max(1);
        while self.rasters.len() > max_entries || self.raster_bytes > self.config.max_bytes {
            let victim = self
                .rasters
                .iter()
                .filter(|(_, entry)| entry.last_frame < self.frame_epoch)
                .min_by_key(|(_, entry)| entry.last_use)
                .map(|(key, _)| key.clone());
            let Some(victim) = victim else {
                // Every cached entry was touched during the current frame; do
                // not churn IDs mid-frame.
                break;
            };
            if let Some(removed) = self.rasters.remove(&victim) {
                self.raster_bytes = self.raster_bytes.saturating_sub(removed.raster.rgba.len());
            }
        }
    }

    /// Evict least-recently-used alpha masks to stay within `max_masks`.
    fn evict_masks(&mut self) {
        let max_masks = self.config.max_masks.max(1);
        while self.masks.len() > max_masks {
            let Some(victim) = self
                .masks
                .iter()
                .min_by_key(|(_, entry)| entry.last_use)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.masks.remove(&victim);
        }
    }

    /// Record a negative miss for `name`, bounding miss-cache memory.
    fn record_miss(&mut self, name: &str) {
        if self.config.max_misses == 0 {
            return;
        }
        let stamp = self.next_use();
        if let Some(existing) = self.misses.get_mut(name) {
            *existing = stamp;
            return;
        }
        while self.misses.len() >= self.config.max_misses {
            let Some(victim) = self
                .misses
                .iter()
                .min_by_key(|(_, stamp)| **stamp)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            self.misses.remove(&victim);
        }
        self.misses.insert(name.to_owned(), stamp);
    }
}

impl IconProvider for IconCache {
    fn begin_frame(&mut self) {
        self.frame_epoch = self.frame_epoch.saturating_add(1);
    }

    fn resolve(&mut self, request: IconRequest<'_>) -> Option<IconRaster> {
        if !is_valid_icon_name(request.name) {
            return None;
        }

        let canvas = CanvasSize::for_cells(request.cols, request.cell_pixels);
        let mask_lookup = MaskLookup {
            name: request.name,
            stroke_tenths: request.stroke_tenths,
            scale_percent: request.scale_percent,
            align: request.align,
            filled: request.filled,
            cols: request.cols,
            canvas,
        };
        let raster_lookup = RasterLookup {
            mask: mask_lookup,
            fg: request.fg,
        };

        // Level 1: exact tinted raster cache hit (zero heap allocation).
        let stamp = self.next_use();
        let frame_epoch = self.frame_epoch;
        if let Some(entry) = self.rasters.get_mut(&raster_lookup as &dyn RasterKeyView) {
            entry.last_frame = frame_epoch;
            entry.last_use = stamp;
            return Some(entry.raster.clone());
        }

        // Fast-reject cached negative misses without re-querying or reparsing.
        if let Some(miss_stamp) = self.misses.get_mut(request.name) {
            *miss_stamp = stamp;
            return None;
        }

        // Level 2: reusable alpha mask hit (cheap re-tint, no SVG re-parse).
        if let Some(mask_entry) = self.masks.get_mut(&mask_lookup as &dyn MaskKeyView) {
            mask_entry.last_use = stamp;
            let rgba = Arc::new(mask_entry.mask.tint(request.fg));
            let raster = IconRaster {
                id: GraphicId::allocate(),
                revision: 1,
                width: mask_entry.mask.width,
                height: mask_entry.mask.height,
                rgba,
            };
            let owned_key = RasterKey {
                mask: owned_mask_key(mask_lookup),
                fg: request.fg,
            };
            self.raster_bytes = self.raster_bytes.saturating_add(raster.rgba.len());
            self.rasters.insert(
                owned_key,
                RasterEntry {
                    raster: raster.clone(),
                    last_frame: frame_epoch,
                    last_use: stamp,
                },
            );
            self.evict_rasters();
            return Some(raster);
        }

        // Level 3: rasterize from the highest-priority valid candidate source.
        let mut produced: Option<(Option<AlphaMask>, Vec<u8>)> = None;
        self.source.visit_candidates(request.name, &mut |asset| {
            match asset {
                IconAsset::StrokedSvgInner(inner) => {
                    if let Some(mask) = rasterize_stroked_inner(
                        inner,
                        canvas,
                        request.cols,
                        request.stroke_tenths,
                        request.scale_percent,
                        request.align,
                        request.filled,
                    ) {
                        let rgba = mask.tint(request.fg);
                        produced = Some((Some(mask), rgba));
                        return true;
                    }
                }
                IconAsset::RawSvg(raw) => {
                    if let Some(rgba) = rasterize_raw_svg(
                        raw,
                        request.fg,
                        canvas,
                        request.cols,
                        request.stroke_tenths,
                        request.scale_percent,
                        request.align,
                    ) {
                        produced = Some((None, rgba));
                        return true;
                    }
                }
            }
            false
        });

        let Some((maybe_mask, rgba)) = produced else {
            self.record_miss(request.name);
            return None;
        };

        let owned_mask = owned_mask_key(mask_lookup);
        if let Some(mask) = maybe_mask {
            self.masks.insert(
                owned_mask.clone(),
                MaskEntry {
                    mask,
                    last_use: stamp,
                },
            );
            self.evict_masks();
        }

        let raster = IconRaster {
            id: GraphicId::allocate(),
            revision: 1,
            width: canvas.width,
            height: canvas.height,
            rgba: Arc::new(rgba),
        };
        self.raster_bytes = self.raster_bytes.saturating_add(raster.rgba.len());
        self.rasters.insert(
            RasterKey {
                mask: owned_mask,
                fg: request.fg,
            },
            RasterEntry {
                raster: raster.clone(),
                last_frame: frame_epoch,
                last_use: stamp,
            },
        );
        self.evict_rasters();
        Some(raster)
    }
}

/// Convert a borrowed [`MaskLookup`] into an owned [`MaskKey`].
fn owned_mask_key(lookup: MaskLookup<'_>) -> MaskKey {
    MaskKey {
        name: lookup.name.to_owned(),
        stroke_tenths: lookup.stroke_tenths,
        scale_percent: lookup.scale_percent,
        align: lookup.align,
        filled: lookup.filled,
        cols: lookup.cols,
        canvas: lookup.canvas,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::{LayeredIconSet, SvgDirIconSet};

    fn req<'a>(name: &'a str) -> IconRequest<'a> {
        IconRequest {
            name,
            fg: (240, 240, 240),
            cols: 2,
            cell_pixels: Some((18, 36)),
            stroke_tenths: 20,
            scale_percent: 78,
            align: IconAlign::Start,
            filled: false,
        }
    }

    fn alpha_sum(rgba: &[u8]) -> u64 {
        rgba.as_chunks::<4>()
            .0
            .iter()
            .map(|px| u64::from(px[3]))
            .sum()
    }

    #[test]
    fn stroke_width_changes_pixel_coverage_visibly() {
        let mut cache = IconCache::lucide();
        let thin = cache
            .resolve(IconRequest {
                stroke_tenths: 10,
                ..req("play")
            })
            .expect("thin play");
        let thick = cache
            .resolve(IconRequest {
                stroke_tenths: 35,
                ..req("play")
            })
            .expect("thick play");
        assert!(thin.is_valid() && thick.is_valid());
        assert_ne!(thin.id, thick.id);
        assert!(
            alpha_sum(&thick.rgba) > alpha_sum(&thin.rgba) * 2,
            "thicker stroke must produce materially more pixel coverage"
        );
    }

    #[test]
    fn one_col_and_two_col_sizing_respects_cell_pixels_and_default() {
        let mut cache = IconCache::lucide();
        let hidpi_2col = cache
            .resolve(IconRequest {
                cell_pixels: Some((18, 36)),
                cols: 2,
                ..req("play")
            })
            .unwrap();
        assert_eq!((hidpi_2col.width, hidpi_2col.height), (36, 36));

        let logical_2col = cache
            .resolve(IconRequest {
                cell_pixels: Some((9, 18)),
                cols: 2,
                ..req("play")
            })
            .unwrap();
        assert_eq!((logical_2col.width, logical_2col.height), (36, 36));
        assert_eq!(
            hidpi_2col.id, logical_2col.id,
            "equivalent physical boxes share cache key"
        );

        let one_col = cache
            .resolve(IconRequest {
                cell_pixels: Some((18, 36)),
                cols: 1,
                ..req("play")
            })
            .unwrap();
        assert_eq!((one_col.width, one_col.height), (18, 36));
        assert!(alpha_sum(&one_col.rgba) > 0);

        let fallback_none = cache
            .resolve(IconRequest {
                cell_pixels: None,
                cols: 2,
                ..req("pause")
            })
            .unwrap();
        assert_eq!((fallback_none.width, fallback_none.height), (32, 32));
    }

    #[test]
    fn retinting_reuses_alpha_mask_and_allocates_distinct_graphic_ids() {
        let mut cache = IconCache::lucide();
        let white = cache
            .resolve(IconRequest {
                fg: (255, 255, 255),
                ..req("volume-2")
            })
            .unwrap();
        let cyan = cache
            .resolve(IconRequest {
                fg: (0, 200, 255),
                ..req("volume-2")
            })
            .unwrap();
        assert_eq!(cache.mask_count(), 1, "re-tinting reuses one alpha mask");
        assert_eq!(cache.raster_count(), 2);
        assert_ne!(white.id, cyan.id);

        // Verify tinted pixels carry the requested RGB color.
        let cyan_px = cyan
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .find(|px| px[3] > 200)
            .expect("opaque icon pixel");
        assert_eq!((cyan_px[0], cyan_px[1], cyan_px[2]), (0, 200, 255));
    }

    #[test]
    fn same_frame_entries_are_never_evicted_and_older_frames_evict_lru() {
        let mut cache = IconCache::with_config(
            Box::new(LucideIconSet::new()),
            IconCacheConfig {
                max_entries: 3,
                max_bytes: 1024 * 1024,
                max_masks: 16,
                max_misses: 16,
            },
        );
        cache.begin_frame();
        // Touch 5 distinct variants in the same frame (> max_entries = 3).
        let ids: Vec<_> = ["play", "pause", "volume-2", "volume-1", "volume-x"]
            .into_iter()
            .map(|name| cache.resolve(req(name)).unwrap().id)
            .collect();
        assert_eq!(
            cache.raster_count(),
            5,
            "current-frame icons must not evict each other mid-frame"
        );
        // Re-resolving inside the same frame returns the exact same IDs.
        assert_eq!(cache.resolve(req("play")).unwrap().id, ids[0]);

        // Next frame: touching one new variant evicts earlier-frame LRU entries
        // back down to max_entries.
        cache.begin_frame();
        let _ = cache.resolve(req("volume-off")).unwrap();
        assert_eq!(cache.raster_count(), 3);
    }

    #[test]
    fn negative_misses_are_cached_and_bounded() {
        let mut cache = IconCache::with_config(
            Box::new(LucideIconSet::new()),
            IconCacheConfig {
                max_entries: 16,
                max_bytes: 1024 * 1024,
                max_masks: 16,
                max_misses: 2,
            },
        );
        assert!(cache.resolve(req("unknown-a")).is_none());
        assert!(cache.resolve(req("unknown-b")).is_none());
        assert!(cache.resolve(req("unknown-c")).is_none());
        assert_eq!(cache.miss_count(), 2);
    }

    #[test]
    fn user_svg_override_precedence_current_color_and_malformed_fallthrough() {
        let tmp = TempDir::new().unwrap();
        // Solid square using currentColor and root stroke-width.
        let custom_play = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor" stroke="currentColor" stroke-width="2"><rect x="3" y="3" width="18" height="18"/></svg>"#;
        fs::write(tmp.path().join("play.svg"), custom_play).unwrap();
        // Malformed SVG for pause should fall through to Lucide's valid pause.
        fs::write(tmp.path().join("pause.svg"), "<svg><unclosed").unwrap();
        // SVG attempting to link an external file or data URI must not render
        // external image.
        let linked = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><image href="/etc/passwd" width="24" height="24"/></svg>"#;
        fs::write(tmp.path().join("linked-only.svg"), linked).unwrap();

        let dir_set = SvgDirIconSet::load(tmp.path()).unwrap();
        let layered = LayeredIconSet::new()
            .with_source(dir_set)
            .with_source(LucideIconSet::new());

        let mut user_cache = IconCache::new(layered);
        let mut lucide_only = IconCache::lucide();

        let overridden_play = user_cache
            .resolve(IconRequest {
                fg: (10, 220, 40),
                ..req("play")
            })
            .expect("custom play");
        let stock_play = lucide_only
            .resolve(IconRequest {
                fg: (10, 220, 40),
                ..req("play")
            })
            .expect("stock play");
        assert!(
            alpha_sum(&overridden_play.rgba) > alpha_sum(&stock_play.rgba) * 2,
            "custom solid square play.svg must override outlined Lucide play"
        );
        let green_px = overridden_play
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .find(|px| px[3] > 200)
            .expect("opaque custom pixel");
        assert_eq!((green_px[0], green_px[1], green_px[2]), (10, 220, 40));

        // Corrupt pause.svg falls through cleanly to Lucide's pause icon.
        let fallback_pause = user_cache
            .resolve(req("pause"))
            .expect("lucide pause fallthrough");
        assert!(alpha_sum(&fallback_pause.rgba) > 0);

        // External linked image resolves to empty transparent canvas (never
        // reads disk).
        let linked_raster = user_cache
            .resolve(req("linked-only"))
            .expect("parsed empty svg");
        assert_eq!(alpha_sum(&linked_raster.rgba), 0);
    }
}
