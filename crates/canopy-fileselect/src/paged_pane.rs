//! Paged visual document viewer widget (`PagedImagePane`).
//!
//! Wraps an inner [`ImageView`] (inheriting Kitty graphics, cached mosaic
//! rendering, zoom, pan, and refit) together with page state (`page`,
//! `page_count`) and footer status reporting. Shared by the browser's main
//! view and pinned persistent tabs.

use std::sync::Arc;

use canopy::{
    Context, TypedId, ViewContext, Widget,
    error::Result,
    icon::Icon,
    layout::{Layout, LayoutOverride, ScrollDirection},
    status::StatusItem,
    text::{Span, SpanLine},
};
use canopy_widgets::{ImageView, image::RgbaImage};

/// Footer status priority for the page indicator (beside the document kind).
const PAGE_PRIORITY: i32 = 41;

/// Visual viewer for multi-page rasterized documents such as PDFs or comic
/// archives.
///
/// The pane owns page state and renders the active page inside a child
/// [`ImageView`]. Because the [`ImageView`] is a child node, stock
/// `image_view.zoom` bindings automatically reach it whenever this pane is
/// visible and focused.
pub struct PagedImagePane {
    /// Mounted child [`ImageView`].
    image: Option<TypedId<ImageView>>,
    /// Whether the child image takes focus (used for standalone pinned tabs).
    focusable: bool,
    /// Zero-based current page index.
    page: usize,
    /// Total pages in the active document (0 while empty/unloaded).
    page_count: usize,
    /// Last rendered page pixels (shared with the child `ImageView` and for
    /// clipboard copy of the current page).
    current_rgba: Option<Arc<RgbaImage>>,
    /// Optional page requested by user navigation on a standalone pinned pane.
    pending_page: Option<usize>,
    /// Direction of the last page turn (`1` forward, `-1` backward).
    page_direction: i32,
}

impl Default for PagedImagePane {
    fn default() -> Self {
        Self::new()
    }
}

impl PagedImagePane {
    /// Create an empty paged visual viewer.
    #[must_use]
    pub fn new() -> Self {
        Self {
            image: None,
            focusable: false,
            page: 0,
            page_count: 0,
            current_rgba: None,
            pending_page: None,
            page_direction: 1,
        }
    }

    /// Set whether this pane accepts focus directly (enabled for pinned tabs).
    #[must_use]
    pub const fn with_focusable(mut self, focusable: bool) -> Self {
        self.focusable = focusable;
        self
    }

    /// Set the initial zero-based page before the first load arrives.
    #[must_use]
    pub const fn with_initial_page(mut self, page: usize) -> Self {
        self.page = page;
        self
    }

    /// Return the zero-based current page index.
    #[must_use]
    pub const fn page(&self) -> usize {
        self.page
    }

    /// Return the total page count (0 if nothing is loaded).
    #[must_use]
    pub const fn page_count(&self) -> usize {
        self.page_count
    }

    /// Return the direction of the most recent page step (`1` or `-1`).
    #[must_use]
    pub const fn page_direction(&self) -> i32 {
        self.page_direction
    }

    /// Return whether a rendered page image is currently loaded.
    #[must_use]
    pub const fn has_current_image(&self) -> bool {
        self.current_rgba.is_some()
    }

    /// Return a clone of the currently displayed page's RGBA image, if loaded.
    #[must_use]
    pub fn current_image(&self) -> Option<RgbaImage> {
        self.current_rgba.as_deref().cloned()
    }

    /// Take any page index requested by navigation commands (consumed by a
    /// pin's poll loop to kick off background rendering).
    pub fn take_pending_page(&mut self) -> Option<usize> {
        self.pending_page.take()
    }

    /// Update the displayed page pixels and page metadata.
    pub fn set_page_image(
        &mut self,
        context: &mut dyn Context,
        page: usize,
        page_count: usize,
        rgba: RgbaImage,
    ) -> Result<()> {
        self.page = page;
        self.page_count = page_count;
        let shared = Arc::new(rgba);
        if let Some(image) = self.image {
            let view_rgba = Arc::clone(&shared);
            context.update(image, |view: &mut ImageView| {
                view.set_shared_image(view_rgba);
            })?;
        }
        self.current_rgba = Some(shared);
        Ok(())
    }

    /// Set the target page before its pixels arrive (without blanking the
    /// prior page, so the anti-flicker placeholder delay stays smooth).
    pub fn set_target_page(&mut self, page: usize) {
        self.page = page;
    }

    /// Clear the displayed image and reset page metadata.
    pub fn clear(&mut self, context: &mut dyn Context) -> Result<()> {
        self.current_rgba = None;
        self.page = 0;
        self.page_count = 0;
        self.pending_page = None;
        if let Some(image) = self.image {
            context.update(image, |view: &mut ImageView| view.clear())?;
        }
        Ok(())
    }

    /// Clear only the displayed pixels while keeping page indices intact (for
    /// the anti-flicker timeout).
    pub fn clear_pixels(&mut self, context: &mut dyn Context) -> Result<()> {
        self.current_rgba = None;
        if let Some(image) = self.image {
            context.update(image, |view: &mut ImageView| view.clear())?;
        }
        Ok(())
    }

    /// Return whether the inner page image is currently zoomed larger than its
    /// viewport.
    #[must_use]
    pub fn is_zoomed(&self, context: &dyn ViewContext) -> bool {
        self.image
            .and_then(|node| context.view_of(node))
            .is_some_and(|view| {
                let size = view.content_size();
                view.canvas.w > size.w || view.canvas.h > size.h
            })
    }

    /// Return whether a zoomed page still has content to its right.
    #[must_use]
    pub fn can_pan_right(&self, context: &dyn ViewContext) -> bool {
        self.image
            .and_then(|node| context.view_of(node))
            .is_some_and(|view| view.scroll.x.saturating_add(view.content_size().w) < view.canvas.w)
    }

    /// Compute and record a stepped page index by `delta`. Returns the new
    /// zero-based page if the page changed.
    pub fn step_page(&mut self, delta: i32) -> Option<usize> {
        if self.page_count == 0 || delta == 0 {
            return None;
        }
        let target = if delta > 0 {
            self.page
                .saturating_add(delta.unsigned_abs() as usize)
                .min(self.page_count - 1)
        } else {
            self.page.saturating_sub(delta.unsigned_abs() as usize)
        };
        if target == self.page {
            return None;
        }
        self.page_direction = if delta > 0 { 1 } else { -1 };
        self.page = target;
        self.pending_page = Some(target);
        Some(target)
    }

    /// Jump to zero-based `page` (clamped to `0..page_count`). Returns the new
    /// page if it changed.
    pub fn jump_to_page(&mut self, page: usize) -> Option<usize> {
        if self.page_count == 0 {
            return None;
        }
        let target = page.min(self.page_count - 1);
        if target == self.page {
            return None;
        }
        self.page_direction = if target > self.page { 1 } else { -1 };
        self.page = target;
        self.pending_page = Some(target);
        Some(target)
    }

    /// Fit the displayed page image back to the viewport.
    pub fn fit(&mut self, context: &mut dyn Context) -> Result<()> {
        if let Some(image) = self.image {
            context.with_widget_mut(image, |view: &mut ImageView, ctx| view.fit(ctx))?;
        }
        Ok(())
    }

    /// Pan the zoomed page image in `dir`.
    pub fn pan(&mut self, context: &mut dyn Context, dir: ScrollDirection) -> Result<()> {
        if let Some(image) = self.image {
            context.with_widget_mut(image, |view: &mut ImageView, ctx| view.pan(ctx, dir))?;
        }
        Ok(())
    }
}

impl Widget for PagedImagePane {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn on_mount(&mut self, context: &mut dyn Context) -> Result<()> {
        let image =
            context.add_child(context.node_id(), ImageView::empty().with_focusable(false))?;
        context.set_layout_override(image, LayoutOverride::fill())?;
        if let Some(rgba) = &self.current_rgba {
            let shared = Arc::clone(rgba);
            context.update(image, |view: &mut ImageView| view.set_shared_image(shared))?;
        }
        self.image = Some(image);
        Ok(())
    }

    fn accept_focus(&self, _context: &dyn ViewContext) -> bool {
        self.focusable
    }

    fn status(&self, context: &dyn ViewContext) -> Vec<StatusItem> {
        if self.page_count == 0 {
            return Vec::new();
        }
        let current = self.page + 1;
        let total = self.page_count;
        if context.icons_active() {
            let compact = SpanLine::from([
                Span::icon("unit", Icon::new("book-open").with_cols(1), "p"),
                Span::new("unit", " "),
                Span::new("value", current.to_string()),
                Span::new("label", "/"),
                Span::new("value", total.to_string()),
            ]);
            return vec![
                StatusItem::new("page")
                    .at_end()
                    .priority(PAGE_PRIORITY)
                    .icon("unit", Icon::new("book-open"), "p ")
                    .span("value", current.to_string())
                    .span("label", " / ")
                    .span("value", total.to_string())
                    .compact(compact),
            ];
        }
        let compact = SpanLine::from([
            Span::new("unit", "p. "),
            Span::new("value", current.to_string()),
            Span::new("label", "/"),
            Span::new("value", total.to_string()),
        ]);
        vec![
            StatusItem::new("page")
                .at_end()
                .priority(PAGE_PRIORITY)
                .span("unit", "page ")
                .span("value", current.to_string())
                .span("label", " / ")
                .span("value", total.to_string())
                .compact(compact),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_and_jump_clamp_to_page_bounds() {
        let mut pane = PagedImagePane::new();
        assert_eq!(pane.step_page(1), None);

        pane.page_count = 5;
        assert_eq!(pane.step_page(-1), None);
        assert_eq!(pane.step_page(1), Some(1));
        assert_eq!(pane.page(), 1);
        assert_eq!(pane.page_direction(), 1);

        assert_eq!(pane.jump_to_page(99), Some(4));
        assert_eq!(pane.page(), 4);
        assert_eq!(pane.step_page(1), None);

        assert_eq!(pane.step_page(-2), Some(2));
        assert_eq!(pane.page_direction(), -1);
        assert_eq!(pane.take_pending_page(), Some(2));
        assert_eq!(pane.take_pending_page(), None);
    }
}
