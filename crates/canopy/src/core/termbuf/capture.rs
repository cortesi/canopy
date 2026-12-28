//! A frame as styled text, for renderers outside the terminal.

use std::io::{Read, Write};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use itty_protocol::{Arms, Direction, Junction, Layer, Outside, Quadrant, Style};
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
    /// Rule repeated in every cell of this strip.
    pub junction: CapturedJunction,
}

/// A resolved rule above text and images. Named colors keep each arm and
/// region addressable from Luau even when other colors are absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct CapturedJunction {
    /// Left, right, top and bottom arms in bits 8 through 11.
    pub arms: u16,
    /// Thickness in 1/256 of the cell width.
    pub width: u8,
    /// Independent divider thickness on a decorated T, in 1/256 of a column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stem_width: Option<u8>,
    /// Color at the intersection and on arms without an override.
    #[schemars(with = "schema::Color")]
    pub color: itty_protocol::Color,
    /// Line pattern.
    #[schemars(with = "schema::Style")]
    pub style: Style,
    /// Radius in 1/256 of the cell width, zero for a square corner.
    pub radius: u16,
    /// Position from the left in 1/256 of the available horizontal travel.
    pub x: u16,
    /// Position from the top in 1/256 of the available vertical travel.
    pub y: u16,
    /// Color of one stroke width of clearance over backdrop text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<schema::Outside>")]
    pub gap: Option<Outside>,
    /// Main stroke interval and the line outside it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<schema::Span>")]
    pub span: Option<itty_protocol::JunctionSpan>,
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
    /// Reconstruct the terminal rule for the cells of this run.
    pub fn junction(&self) -> Junction {
        self.junction.into()
    }
}

impl From<CapturedJunction> for Junction {
    fn from(point: CapturedJunction) -> Self {
        Self {
            arms: point.arms,
            x: point.x,
            y: point.y,
            width: point.width,
            color: point.color,
            style: point.style,
            span: point.span,
            stem_width: point.stem_width,
            arm_colors: [point.left, point.right, point.top, point.bottom],
            layer: Layer::Above,
            overlay_fills: true,
            gap: point.gap,
            radius: point.radius,
            fills: [point.nw, point.ne, point.se, point.sw],
        }
    }
}

impl CapturedJunction {
    /// Decode the numeric arm mask. Reject zero and all unrelated bits.
    pub const fn directions(&self) -> Option<Arms> {
        Arms::from_bits(self.arms)
    }

    /// Ink override for one arm, if distinct from the center.
    pub const fn arm_color(&self, direction: Direction) -> Option<itty_protocol::Color> {
        [self.left, self.right, self.top, self.bottom][direction.index()]
    }

    /// Fill in the chosen quadrant. None preserves the underlying samples.
    pub const fn fill(&self, quadrant: Quadrant) -> Option<Outside> {
        [self.nw, self.ne, self.se, self.sw][quadrant.index()]
    }

    /// Name the optional colors in a resolved rule for scripts and JSON.
    pub(super) fn from_rule(node: Junction) -> Self {
        let [nw, ne, se, sw] = node.fills;
        let [left, right, top, bottom] = node.arm_colors;
        Self {
            arms: node.arms,
            width: node.width,
            color: node.color,
            style: node.style,
            radius: node.radius,
            x: node.x,
            y: node.y,
            gap: node.gap,
            span: node.span,
            stem_width: node.stem_width,
            left,
            right,
            top,
            bottom,
            nw,
            ne,
            se,
            sw,
        }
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

    /// A partial straight stroke.
    #[derive(JsonSchema)]
    pub(super) struct Span {
        /// First included position, in 256ths of a cell.
        start: u16,
        /// First excluded position.
        end: u16,
        /// Width of the line outside the interval.
        width: u8,
        /// Position of that line across the cell.
        position: u16,
        /// Ink outside the interval.
        color: Color,
        /// Pattern outside the interval.
        style: Style,
    }

    /// Line pattern.
    #[derive(JsonSchema)]
    pub(super) enum Style {
        /// Continuous.
        Solid,
        /// Two parallel strokes.
        Double,
        /// Dashes.
        Dashed,
        /// Dots.
        Dotted,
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
        let cells = self
            .borders
            .iter()
            .map(|(&index, &rule)| (index, border::canonical(rule)))
            .collect();
        border::strips(self.size.w, cells)
            .map(|strip| BorderRun {
                x: strip.start.x,
                y: strip.start.y,
                vertical: strip.rows > 1,
                len: u32::from(strip.rows.max(strip.cols)),
                junction: CapturedJunction::from_rule(strip.value),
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
    fn capturing_a_matching_arm_does_not_lose_its_color_when_the_center_changes() {
        let plain = ResolvedStyle::new(Color::White, Color::Black, AttrSet::default());
        let mut buf = TermBuf::new(Size::new(1, 1), ' ', plain).expect("buffer");
        let ink = itty_protocol::Color::Palette(12);
        buf.borders.insert(
            0,
            Junction {
                arms: 768,
                x: 128,
                y: 128,
                width: 24,
                color: ink,
                style: Style::Dashed,
                span: None,
                stem_width: None,
                arm_colors: [Some(ink), None, None, None],
                layer: Layer::Above,
                overlay_fills: true,
                radius: 0,
                gap: Some(Outside::Default),
                fills: [None; 4],
            },
        );
        assert_eq!(buf.borders()[0].junction.left, None);
        buf.borders.get_mut(&0).expect("rule").color = itty_protocol::Color::Foreground;
        let json = serde_json::to_value(buf.capture()).expect("json");
        let back: ScreenCapture = serde_json::from_value(json).expect("capture");
        assert_eq!(back.borders[0].junction.left, Some(ink));
        assert_eq!(back.borders[0].junction(), buf.borders[&0]);
    }

    #[test]
    fn captured_geometry_keeps_numeric_masks_and_distinct_color_orders() {
        let colors = [4, 5, 6, 7].map(|n| Some(itty_protocol::Color::Palette(n)));
        let fills = [8, 9, 10, 11].map(|n| Some(Outside::Palette(n)));
        let mut rule = Junction {
            arms: 3840,
            x: 128,
            y: 128,
            width: 24,
            color: itty_protocol::Color::Foreground,
            style: Style::Solid,
            layer: Layer::Above,
            radius: 0,
            overlay_fills: true,
            gap: None,
            span: None,
            stem_width: None,
            arm_colors: colors,
            fills,
        };
        let captured = CapturedJunction::from_rule(rule);
        for direction in Direction::ALL {
            assert_eq!(captured.arm_color(direction), colors[direction.index()]);
        }
        for quadrant in Quadrant::ALL {
            assert_eq!(captured.fill(quadrant), fills[quadrant.index()]);
        }
        rule.arm_colors = [None; 4];
        rule.fills = [None; 4];
        for raw in 1..=15 {
            rule.arms = raw << 8;
            let captured = CapturedJunction::from_rule(rule);
            let bits = captured.directions().unwrap().bits();
            assert_eq!(bits, rule.arms);
            let json = serde_json::to_value(captured).unwrap();
            assert_eq!(json["arms"], bits);
            let back: CapturedJunction = serde_json::from_value(json).unwrap();
            assert_eq!(Junction::from(back), rule);
        }
        for bad in [0, 1, 255, 4096, 65535] {
            rule.arms = bad;
            assert!(CapturedJunction::from_rule(rule).directions().is_none());
        }
    }

    #[test]
    fn a_capture_color_rejects_a_signed_channel() {
        let style = serde_json::json!({ "fg": "#+f+f+f", "bg": "#000000" });
        assert!(serde_json::from_value::<CaptureStyle>(style).is_err());
    }
}
