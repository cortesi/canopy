//! Hardened SVG rasterization and monochrome alpha-mask tinting.

use std::borrow::Cow;

use canopy::{icon::IconAlign, render::GraphicsCapabilities};
use resvg::{
    tiny_skia::{Pixmap, Transform},
    usvg::{ImageHrefResolver, Options, Tree},
};

/// Pixel dimensions for an icon canvas (`cols * phys_cell_w` by `phys_cell_h`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CanvasSize {
    /// Width in physical pixels.
    pub(crate) width: u32,
    /// Height in physical pixels.
    pub(crate) height: u32,
}

impl CanvasSize {
    /// Compute physical canvas dimensions for `cols` terminal cells.
    pub(crate) fn for_cells(cols: u8, cell_pixels: Option<(u16, u16)>) -> Self {
        let caps = GraphicsCapabilities {
            kitty_placeholders: true,
            cell_pixels,
        };
        let (cell_w, cell_h) = caps.physical_cell_pixels();
        let cols = u32::from(cols.max(1));
        Self {
            width: cell_w.saturating_mul(cols).clamp(1, 512),
            height: cell_h.clamp(1, 256),
        }
    }
}

/// Pre-rasterized monochrome alpha mask of a [`CanvasSize`], reusable across
/// any foreground tint color without re-parsing the SVG.
#[derive(Clone, Debug)]
pub struct AlphaMask {
    /// One coverage byte per pixel (`0..=255`).
    pub(crate) alpha: Vec<u8>,
}

impl AlphaMask {
    /// Tint this alpha mask with unassociated-alpha RGBA8 pixels using `fg`.
    pub(crate) fn tint(&self, fg: (u8, u8, u8)) -> Vec<u8> {
        let (red, green, blue) = fg;
        let mut rgba = Vec::with_capacity(self.alpha.len().saturating_mul(4));
        for &alpha in &self.alpha {
            if alpha == 0 {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                rgba.extend_from_slice(&[red, green, blue, alpha]);
            }
        }
        rgba
    }
}

/// Rasterize Lucide-style `24x24` inner SVG elements into a reusable
/// monochrome [`AlphaMask`].
pub fn rasterize_stroked_inner(
    inner: &str,
    canvas: CanvasSize,
    cols: u8,
    stroke_tenths: u8,
    scale_percent: u8,
    align: IconAlign,
    filled: bool,
) -> Option<AlphaMask> {
    let stroke = f32::from(stroke_tenths) / 10.0;
    let fill = if filled { "#ffffff" } else { "none" };
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24" fill="{fill}" stroke="#ffffff" stroke-width="{stroke:.1}" stroke-linecap="round" stroke-linejoin="round">{inner}</svg>"##
    );
    let pixmap = rasterize_svg_bytes(svg.as_bytes(), None, canvas, cols, scale_percent, align)?;
    let alpha = pixmap
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| px[3])
        .collect();
    Some(AlphaMask { alpha })
}

/// Rasterize an arbitrary user `.svg` document into unassociated-alpha RGBA8.
///
/// `currentColor` inherits `fg` through a root CSS stylesheet, and a root
/// `<svg ... stroke-width="...">` attribute is scaled to `stroke_tenths`
/// relative to the document's `viewBox` (when present). External linked and
/// embedded raster images are always refused.
pub fn rasterize_raw_svg(
    raw_svg: &str,
    fg: (u8, u8, u8),
    canvas: CanvasSize,
    cols: u8,
    stroke_tenths: u8,
    scale_percent: u8,
    align: IconAlign,
) -> Option<Vec<u8>> {
    let rewritten = rewrite_root_stroke_width(raw_svg, stroke_tenths);
    let (red, green, blue) = fg;
    let stylesheet = format!("svg {{ color: rgb({red},{green},{blue}); }}");
    let pixmap = rasterize_svg_bytes(
        rewritten.as_bytes(),
        Some(stylesheet),
        canvas,
        cols,
        scale_percent,
        align,
    )?;
    Some(demultiply_rgba(pixmap.data()))
}

/// Parse and rasterize an SVG document under hardened `usvg` options.
fn rasterize_svg_bytes(
    data: &[u8],
    style_sheet: Option<String>,
    canvas: CanvasSize,
    cols: u8,
    scale_percent: u8,
    align: IconAlign,
) -> Option<Pixmap> {
    let options = Options {
        style_sheet,
        image_href_resolver: ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Options::default()
    };
    let tree = Tree::from_data(data, &options).ok()?;
    let size = tree.size();
    let src_w = size.width();
    let src_h = size.height();
    if !src_w.is_finite() || !src_h.is_finite() || src_w <= 0.0 || src_h <= 0.0 {
        return None;
    }

    let mut pixmap = Pixmap::new(canvas.width, canvas.height)?;
    let transform = fit_transform(src_w, src_h, canvas, cols, scale_percent, align);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Some(pixmap)
}

/// Compute the SVG-to-pixmap transform fitting `(src_w, src_h)` optically
/// inside `canvas` using `scale * min(canvas.width, canvas.height)` so both
/// 1-col and 2-col icons stay sharp without clipping.
fn fit_transform(
    src_w: f32,
    src_h: f32,
    canvas: CanvasSize,
    cols: u8,
    scale_percent: u8,
    align: IconAlign,
) -> Transform {
    let box_w = canvas.width as f32;
    let box_h = canvas.height as f32;
    let scale_frac = f32::from(scale_percent) / 100.0;
    // Keep at least a 1px transparent safety margin when possible so GPU
    // linear filtering does not clip outer strokes at cell edges.
    let usable_w = (box_w - 2.0).max(1.0);
    let usable_h = (box_h - 2.0).max(1.0);
    let target_box = (box_w.min(box_h) * scale_frac).min(usable_w).min(usable_h);

    let uniform_scale = target_box / src_w.max(src_h);
    let drawn_w = src_w * uniform_scale;
    let drawn_h = src_h * uniform_scale;

    let ty = (box_h - drawn_h) * 0.5;
    let slack_x = (box_w - drawn_w).max(0.0);
    let tx = if cols <= 1 {
        slack_x * 0.5
    } else {
        match align {
            IconAlign::Start => (slack_x * 0.18).clamp(1.0_f32.min(slack_x * 0.5), slack_x),
            IconAlign::Center => slack_x * 0.5,
            IconAlign::End => {
                let right_pad = (slack_x * 0.18).clamp(1.0_f32.min(slack_x * 0.5), slack_x);
                (slack_x - right_pad).max(0.0)
            }
        }
    };

    Transform::from_scale(uniform_scale, uniform_scale).post_translate(tx, ty)
}

/// Convert premultiplied RGBA8 pixels from `tiny-skia` into unassociated-alpha
/// RGBA8 expected by the Kitty Graphics Protocol.
fn demultiply_rgba(premul: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(premul.len());
    for px in premul.as_chunks::<4>().0 {
        let alpha = px[3];
        if alpha == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else if alpha == 255 {
            out.extend_from_slice(px);
        } else {
            let a = u16::from(alpha);
            let unpremul = |c: u8| -> u8 { ((u16::from(c) * 255 + a / 2) / a).min(255) as u8 };
            out.push(unpremul(px[0]));
            out.push(unpremul(px[1]));
            out.push(unpremul(px[2]));
            out.push(alpha);
        }
    }
    out
}

/// Adjust a root `<svg ... stroke-width="...">` attribute to `stroke_tenths`
/// scaled by `viewBox / 24`, leaving inner elements and fill-only SVGs intact.
fn rewrite_root_stroke_width(svg: &str, stroke_tenths: u8) -> Cow<'_, str> {
    let Some(svg_start) = find_root_svg_tag_start(svg) else {
        return Cow::Borrowed(svg);
    };
    let rest = &svg[svg_start..];
    let Some(tag_end_rel) = rest.find('>') else {
        return Cow::Borrowed(svg);
    };
    let open_tag = &rest[..tag_end_rel];
    let Some((val_start, val_end)) = find_attr_value_span(open_tag, "stroke-width") else {
        return Cow::Borrowed(svg);
    };

    let grid_scale = find_attr_value_span(open_tag, "viewBox")
        .and_then(|(s, e)| parse_viewbox_max(&open_tag[s..e]))
        .map_or(1.0, |max_dim| max_dim / 24.0);
    let scaled_stroke = (f32::from(stroke_tenths) / 10.0) * grid_scale;

    let abs_start = svg_start + val_start;
    let abs_end = svg_start + val_end;
    let mut owned = String::with_capacity(svg.len() + 8);
    owned.push_str(&svg[..abs_start]);
    owned.push_str(&format!("{scaled_stroke:.2}"));
    owned.push_str(&svg[abs_end..]);
    Cow::Owned(owned)
}

/// Locate the byte offset of the opening `<svg` tag (skipping XML
/// prolog/comments).
fn find_root_svg_tag_start(svg: &str) -> Option<usize> {
    let mut pos = 0;
    loop {
        pos += svg[pos..].find('<')?;
        let tag = &svg.as_bytes()[pos + 1..];
        if tag.starts_with(b"!--") {
            pos += svg[pos..].find("-->")?;
        } else if tag
            .get(..3)
            .is_some_and(|name| name.eq_ignore_ascii_case(b"svg"))
            && tag
                .get(3)
                .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>')
        {
            return Some(pos);
        } else {
            pos += 1;
        }
    }
}

/// Find the byte range of the value inside `attr="..."` or `attr='...'` within
/// a single opening tag slice.
fn find_attr_value_span(tag: &str, attr_name: &str) -> Option<(usize, usize)> {
    let bytes = tag.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        while pos < bytes.len() && !bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let name_start = pos;
        while pos < bytes.len()
            && !bytes[pos].is_ascii_whitespace()
            && bytes[pos] != b'='
            && bytes[pos] != b'/'
        {
            pos += 1;
        }
        let name = &tag[name_start..pos];
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if bytes.get(pos) != Some(&b'=') {
            continue;
        }
        pos += 1;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let Some(&quote) = bytes.get(pos).filter(|&&b| b == b'"' || b == b'\'') else {
            continue;
        };
        pos += 1;
        let val_start = pos;
        while pos < bytes.len() && bytes[pos] != quote {
            pos += 1;
        }
        if pos >= bytes.len() {
            return None;
        }
        let val_end = pos;
        pos += 1;
        if name == attr_name {
            return Some((val_start, val_end));
        }
    }
    None
}

/// Parse `min_x min_y width height` from a `viewBox` attribute and return
/// `max(width, height)` when valid and positive.
fn parse_viewbox_max(viewbox: &str) -> Option<f32> {
    let mut parts = viewbox
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty());
    let _x: f32 = parts.next()?.parse().ok()?;
    let _y: f32 = parts.next()?.parse().ok()?;
    let width: f32 = parts.next()?.parse().ok()?;
    let height: f32 = parts.next()?.parse().ok()?;
    (width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0)
        .then_some(width.max(height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_root_stroke_width_scaled_by_viewbox_only() {
        let svg48 = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 48" stroke-width="2"><path d="M4 4h40"/></svg>"#;
        let rewritten = rewrite_root_stroke_width(svg48, 25);
        assert!(
            rewritten.contains(r#"stroke-width="5.00""#),
            "expected 2.5 * (48/24) = 5.00, got: {rewritten}"
        );

        // A tag in a comment before the root is not the root.
        let comment = r#"<?xml version="1.0"?><!-- <svg stroke-width="1"> -->"#;
        assert_eq!(
            rewrite_root_stroke_width(&format!("{comment}{svg48}"), 25),
            format!("{comment}{rewritten}")
        );

        // Fill-only SVG without root stroke-width stays untouched.
        let fill_only = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor"><circle cx="12" cy="12" r="8"/></svg>"#;
        assert_eq!(rewrite_root_stroke_width(fill_only, 30), fill_only);
    }

    #[test]
    fn refuses_embedded_data_uri_raster_images() {
        // 1x1 red PNG embedded as data URI must be rejected by
        // image_href_resolver.
        let data_svg = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><image width="24" height="24" href="data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="/></svg>"#;
        let rgba = rasterize_raw_svg(
            data_svg,
            (255, 255, 255),
            CanvasSize {
                width: 36,
                height: 36,
            },
            2,
            20,
            78,
            IconAlign::Start,
        )
        .expect("svg parses cleanly");
        assert!(
            rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 0),
            "embedded raster image must be refused"
        );
    }
}
