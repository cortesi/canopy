//! A frame as styled text, for renderers outside the terminal.

use std::io::{Read, Write};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use itty_protocol::{BorderSet, Junction, Outside, Placement, Stroke, Style};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

use super::{TermBuf, border};
use crate::{
    render::GraphicPlacement,
    style::{AttrSet, Color, ResolvedStyle},
};

/// The cells of a terminal buffer as styled text: each row is a list of runs
/// of text in one style. A renderer outside the terminal, such as a
/// screenshot, draws a frame from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ScreenCapture {
    /// Width in cells.
    pub width: u32,
    /// Height in cells.
    pub height: u32,
    /// The distinct styles of the frame. A run names its style by index.
    pub styles: Vec<CaptureStyle>,
    /// The runs of each row, top to bottom. The runs of a row fill its
    /// width.
    pub rows: Vec<Vec<CaptureRun>>,
    /// Native Kitty `U=1` graphics referenced by placeholder cells in this
    /// frame.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub graphics: Vec<CaptureGraphic>,
    /// Physical decorations, independent of text and image placeholders.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub borders: Vec<BorderRun>,
}

/// A horizontal or vertical strip of identical cell-border attributes.
/// Masks use version-one segment order. Multiple runs may contribute
/// different strokes to the same cell and repeat its joint attributes.
/// A junction occupies the cell by itself and uses the mask for its arms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BorderRun {
    /// Zero-based column of the first cell.
    pub x: u32,
    /// Zero-based row of the first cell.
    pub y: u32,
    /// Extend downwards when true and to the right otherwise.
    pub vertical: bool,
    /// Number of cells in the run.
    pub len: u32,
    /// Segments drawn with this stroke in each cell.
    pub mask: u16,
    /// Resolved stroke, including displacement for inside edges.
    #[schemars(with = "schema::Stroke")]
    pub stroke: Stroke,
    /// Rounded joint bits for the cell.
    pub joints: u8,
    /// Radius in 1/256 of the cell width.
    pub radius: Option<u16>,
    /// Background outside a rounded corner or displaced edge.
    #[schemars(with = "Option<schema::Outside>")]
    pub outside: Option<Outside>,
    /// Position and region colors of a movable junction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub junction: Option<CapturedJunction>,
}

/// Extra attributes for an intersection. An absent color leaves the region
/// untouched. Named regions keep each fill addressable from Luau even when
/// one of the other regions has no color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct CapturedJunction {
    /// Position from the left in 1/256 of the available horizontal travel.
    pub x: u16,
    /// Position from the top in 1/256 of the available vertical travel.
    pub y: u16,
    /// Paint the region colors above text and images with the upper stroke.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub overlay_fills: bool,
    /// Color of one stroke width of clearance over backdrop text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<schema::Outside>")]
    pub gap: Option<Outside>,
    /// Optional stroke color for the left arm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<schema::Color>")]
    pub left: Option<itty_protocol::Color>,
    /// Optional stroke color for the right arm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<schema::Color>")]
    pub right: Option<itty_protocol::Color>,
    /// Optional stroke color for the top arm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<schema::Color>")]
    pub top: Option<itty_protocol::Color>,
    /// Optional stroke color for the bottom arm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<schema::Color>")]
    pub bottom: Option<itty_protocol::Color>,
    /// Upper left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<schema::Outside>")]
    pub nw: Option<Outside>,
    /// Upper right.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<schema::Outside>")]
    pub ne: Option<Outside>,
    /// Lower right.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<schema::Outside>")]
    pub se: Option<Outside>,
    /// Lower left.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<schema::Outside>")]
    pub sw: Option<Outside>,
}

impl BorderRun {
    /// Reconstruct the movable junction from a captured stroke and its regions.
    pub fn junction(&self) -> Option<Junction> {
        self.junction.map(|point| Junction {
            arms: self.mask,
            x: point.x,
            y: point.y,
            width: self.stroke.width,
            color: self.stroke.color,
            arm_colors: [point.left, point.right, point.top, point.bottom],
            layer: self.stroke.layer,
            overlay_fills: point.overlay_fills,
            gap: point.gap,
            radius: self.radius.unwrap_or(0),
            fills: [point.nw, point.ne, point.se, point.sw],
        })
    }
}

/// Schema equivalents keep terminal clients independent of JSON Schema.
#[expect(
    dead_code,
    reason = "These types describe the serde representations of wire values."
)]
mod schema {
    use schemars::JsonSchema;

    /// Cutout fill.
    #[derive(JsonSchema)]
    pub(super) enum Outside {
        /// Literal RGB value.
        Rgb(u8, u8, u8),
        /// Palette index.
        Palette(u8),
        /// Default background.
        Default,
    }

    /// Stroke color.
    #[derive(JsonSchema)]
    pub(super) enum Color {
        /// Literal RGB value.
        Rgb(u8, u8, u8),
        /// Palette index.
        Palette(u8),
        /// Default foreground.
        Foreground,
    }

    /// Alignment at the edge.
    #[derive(JsonSchema)]
    enum Placement {
        /// Inside the cell.
        Inside,
        /// Centered on the boundary.
        Centered,
    }

    /// Paint order relative to the text.
    #[derive(JsonSchema)]
    enum Layer {
        /// Under glyphs.
        Below,
        /// Over glyphs.
        Above,
    }

    /// Line pattern.
    #[derive(JsonSchema)]
    enum Style {
        /// Continuous.
        Solid,
        /// Two parallel strokes.
        Double,
        /// Dashes.
        Dashed,
        /// Dots.
        Dotted,
    }

    /// Wire stroke.
    #[derive(JsonSchema)]
    pub(super) struct Stroke {
        /// Thickness in 1/256 of the cell width.
        width: u8,
        /// Line color.
        color: Color,
        /// Edge alignment.
        placement: Placement,
        /// Paint layer.
        layer: Layer,
        /// Line pattern.
        style: Style,
        /// Shared-edge priority.
        priority: u8,
        /// Inward displacement in 1/256 of available travel.
        #[schemars(default)]
        offset: u16,
    }
}

/// One native Kitty `U=1` graphic carried alongside a [`ScreenCapture`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CaptureGraphic {
    /// 24-bit Kitty image ID encoded in placeholder cell foregrounds.
    pub id: u32,
    /// Full image width in pixels.
    pub width: u32,
    /// Full image height in pixels.
    pub height: u32,
    /// Virtual placement width in terminal columns.
    pub cols: u32,
    /// Virtual placement height in terminal rows.
    pub rows: u32,
    /// Source crop X origin in pixels.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub src_x: u32,
    /// Source crop Y origin in pixels.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub src_y: u32,
    /// Source crop width in pixels (`0` selects the full remaining width).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub src_width: u32,
    /// Source crop height in pixels (`0` selects the full remaining height).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub src_height: u32,
    /// Zlib-compressed, base64-encoded unassociated-alpha RGBA8 pixels.
    pub rgba_z64: String,
}

/// Maximum RGBA bytes accepted when decoding a [`CaptureGraphic`] (`64 MiB`).
const MAX_DECODED_GRAPHIC_BYTES: u64 = 64 * 1024 * 1024;

impl CaptureGraphic {
    /// Encode a [`GraphicPlacement`] for serialization inside a
    /// [`ScreenCapture`].
    #[must_use]
    pub fn from_placement(placement: &GraphicPlacement) -> Self {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        let compressed = encoder
            .write_all(&placement.rgba)
            .and_then(|()| encoder.finish())
            .unwrap_or_default();
        Self {
            id: placement.id.get(),
            width: placement.width,
            height: placement.height,
            cols: placement.cols,
            rows: placement.rows,
            src_x: placement.src_x,
            src_y: placement.src_y,
            src_width: placement.src_width,
            src_height: placement.src_height,
            rgba_z64: BASE64.encode(compressed),
        }
    }

    /// Decode the zlib-compressed base64 RGBA8 pixel buffer, validating its
    /// length against `width * height * 4`.
    #[must_use]
    pub fn decode_rgba(&self) -> Option<Vec<u8>> {
        let expected = usize::try_from(self.width)
            .ok()?
            .checked_mul(usize::try_from(self.height).ok()?)?
            .checked_mul(4)?;
        if expected == 0 || expected as u64 > MAX_DECODED_GRAPHIC_BYTES {
            return None;
        }
        let compressed = BASE64.decode(&self.rgba_z64).ok()?;
        let decoder = ZlibDecoder::new(compressed.as_slice());
        let mut out = Vec::with_capacity(expected);
        decoder
            .take(expected as u64 + 1)
            .read_to_end(&mut out)
            .ok()?;
        (out.len() == expected).then_some(out)
    }
}

/// Serde skip predicate for zero crop fields.
fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// One style of a [`ScreenCapture`], with resolved colors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CaptureStyle {
    /// Foreground color.
    #[serde(serialize_with = "hex", deserialize_with = "unhex")]
    #[schemars(with = "String")]
    pub fg: [u8; 3],
    /// Background color.
    #[serde(serialize_with = "hex", deserialize_with = "unhex")]
    #[schemars(with = "String")]
    pub bg: [u8; 3],
    /// Text attributes, as a list of the lowercase names of those that are
    /// on.
    #[serde(
        default,
        skip_serializing_if = "no_attrs",
        serialize_with = "attr_names",
        deserialize_with = "parse_attrs"
    )]
    #[schemars(with = "Vec<String>")]
    pub attrs: AttrSet,
}

/// Text in one style.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CaptureRun {
    /// The text.
    pub text: String,
    /// Index of the style in [`ScreenCapture::styles`], from 0.
    pub style: usize,
    /// Cells that the run covers. A wide grapheme covers two, so a renderer
    /// places the next run without measuring the text.
    pub cells: u32,
}

impl CaptureStyle {
    /// Return the capture style of a resolved style.
    fn of(style: ResolvedStyle) -> Self {
        let rgb = |color: Color| {
            let (r, g, b) = color.rgb();
            [r, g, b]
        };
        Self {
            fg: rgb(style.fg),
            bg: rgb(style.bg),
            attrs: style.attrs,
        }
    }
}

impl TermBuf {
    /// Return the resolved border runs without copying any text or graphics.
    pub fn borders(&self) -> Vec<BorderRun> {
        let mut cells = Vec::new();
        for (&index, set) in &self.borders {
            if let Some(node) = set.junction {
                let stroke = Stroke {
                    width: node.width,
                    color: node.color,
                    layer: node.layer,
                    style: Style::Solid,
                    placement: Placement::Inside,
                    priority: 0,
                    offset: 0,
                };
                let [nw, ne, se, sw] = node.fills;
                let [left, right, top, bottom] = node.arm_colors;
                let point = CapturedJunction {
                    left,
                    right,
                    top,
                    bottom,
                    x: node.x,
                    y: node.y,
                    overlay_fills: node.overlay_fills,
                    gap: node.gap,
                    nw,
                    ne,
                    se,
                    sw,
                };
                let radius = (node.radius != 0).then_some(node.radius);
                cells.push((index, (node.arms, stroke, 0, radius, None, Some(point))));
                continue;
            }
            border::strokes(set, &BorderSet::default(), |stroke, mask| {
                cells.push((
                    index,
                    (mask, stroke, set.joints, set.radius, set.outside, None),
                ));
            });
        }
        border::strips(self.size.w, cells)
            .map(|strip| {
                let (mask, stroke, joints, radius, outside, junction) = strip.value;
                BorderRun {
                    x: strip.start.x,
                    y: strip.start.y,
                    vertical: strip.rows > 1,
                    len: u32::from(strip.rows.max(strip.cols)),
                    mask,
                    stroke,
                    joints,
                    radius,
                    outside,
                    junction,
                }
            })
            .collect()
    }

    /// Return the cells as styled text.
    pub fn capture(&self) -> ScreenCapture {
        let mut styles: Vec<CaptureStyle> = Vec::new();
        let mut rows = Vec::with_capacity(self.size.h as usize);
        for y in 0..self.size.h {
            let mut runs: Vec<CaptureRun> = Vec::new();
            for cell in self.row(y) {
                // The base cell of a wide grapheme holds its text and style,
                // and the run that holds it covers the continuation too.
                if cell.continuation {
                    if let Some(run) = runs.last_mut() {
                        run.cells += 1;
                    }
                    continue;
                }
                let style = CaptureStyle::of(cell.style);
                let index = styles.iter().position(|known| *known == style);
                let index = index.unwrap_or_else(|| {
                    styles.push(style);
                    styles.len() - 1
                });
                match runs.last_mut() {
                    Some(run) if run.style == index => {
                        cell.push_text(&mut run.text);
                        run.cells += 1;
                    }
                    _ => {
                        let mut text = String::new();
                        cell.push_text(&mut text);
                        runs.push(CaptureRun {
                            text,
                            style: index,
                            cells: 1,
                        });
                    }
                }
            }
            rows.push(runs);
        }
        let graphics = self
            .graphics
            .iter()
            .map(CaptureGraphic::from_placement)
            .collect();
        ScreenCapture {
            width: self.size.w,
            height: self.size.h,
            styles,
            rows,
            graphics,
            borders: self.borders(),
        }
    }
}

/// Serialize a color as `#rrggbb`.
fn hex<S: Serializer>(rgb: &[u8; 3], serializer: S) -> Result<S::Ok, S::Error> {
    let [r, g, b] = *rgb;
    serializer.serialize_str(&Color::Rgb { r, g, b }.to_hex())
}

/// Return whether no attribute is on.
fn no_attrs(attrs: &AttrSet) -> bool {
    attrs.named().next().is_none()
}

/// Serialize attributes as the names of those that are on.
fn attr_names<S: Serializer>(attrs: &AttrSet, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(attrs.named())
}

/// Deserialize attributes from the names of those that are on.
fn parse_attrs<'de, D: Deserializer<'de>>(deserializer: D) -> Result<AttrSet, D::Error> {
    let mut attrs = AttrSet::default();
    for name in Vec::<String>::deserialize(deserializer)? {
        if !attrs.set_named(&name) {
            return Err(D::Error::custom(format!("unknown attribute `{name}`")));
        }
    }
    Ok(attrs)
}

/// Deserialize a color from `#rrggbb`.
fn unhex<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 3], D::Error> {
    let text = String::deserialize(deserializer)?;
    let (r, g, b) = Color::from_hex(&text)
        .ok_or_else(|| D::Error::custom(format!("color `{text}` is not #rrggbb")))?
        .rgb();
    Ok([r, g, b])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::{Line, Size};

    #[test]
    fn a_capture_groups_cells_into_runs_and_round_trips() {
        let plain = ResolvedStyle::new(Color::White, Color::Black, AttrSet::default());
        let bold = ResolvedStyle::new(
            Color::Rgb { r: 1, g: 2, b: 3 },
            Color::Black,
            AttrSet {
                bold: true,
                ..AttrSet::default()
            },
        );
        let mut buf = TermBuf::new(Size::new(6, 2), ' ', plain).expect("buffer");
        buf.text(&bold, Line::new(1, 0, 4), "ab界").expect("text");
        let capture = buf.capture();
        assert_eq!(capture.styles.len(), 2);
        let texts: Vec<_> = capture.rows[0]
            .iter()
            .map(|run| (run.text.as_str(), run.style, run.cells))
            .collect();
        // The wide grapheme covers two cells of its run.
        assert_eq!(texts, [(" ", 0, 1), ("ab界", 1, 4), (" ", 0, 1)]);
        assert_eq!(capture.rows[1].len(), 1);
        assert_eq!(capture.rows[1][0].text, "      ");

        let json = serde_json::to_value(&capture).expect("json");
        assert_eq!(json["styles"][1]["fg"], "#010203");
        assert_eq!(json["styles"][1]["attrs"], serde_json::json!(["bold"]));
        assert!(json["styles"][0].get("attrs").is_none());
        let back: ScreenCapture = serde_json::from_value(json.clone()).expect("parse");
        assert_eq!(back, capture);
        let mut unknown = json;
        unknown["styles"][1]["attrs"] = serde_json::json!(["Bold"]);
        assert!(serde_json::from_value::<ScreenCapture>(unknown).is_err());
    }

    #[test]
    fn a_capture_color_rejects_a_signed_channel() {
        let style = serde_json::json!({ "fg": "#+f+f+f", "bg": "#000000" });
        assert!(serde_json::from_value::<CaptureStyle>(style).is_err());
    }
}
