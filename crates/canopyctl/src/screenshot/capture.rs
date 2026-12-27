//! Render an independently calibrated receipt without launching an app.

use std::{
    fs::File,
    io::{BufReader, BufWriter, Read, Write},
    path::PathBuf,
};

use anyhow::{Context as _, Result, ensure};
use canopy::{
    geom::Size,
    render::{MAX_PLACEHOLDER_DIM, RenderLimits, ScreenCapture},
    style::Color,
};
use clap::Args;
use image::ImageFormat;
use serde::Deserialize;

use super::{Screenshot, ScreenshotOptions};

/// A saved Canopy publication and the receiver's measured grid.
#[derive(Args)]
pub struct RenderCapture {
    /// JSON envelope saved by the frame fixture.
    #[arg(value_name = "FRAME.json")]
    frame: PathBuf,
    /// Destination for the lossless image.
    #[arg(long, value_name = "FRAME.png")]
    out: PathBuf,
    /// Also write the same image as tightly packed, opaque RGBA8 rows.
    #[arg(long, value_name = "FRAME.rgba")]
    rgba: Option<PathBuf>,
}

/// A literal #rrggbb from a receiver profile.
#[derive(Deserialize)]
#[serde(try_from = "String")]
struct Rgb([u8; 3]);

impl TryFrom<String> for Rgb {
    type Error = anyhow::Error;

    fn try_from(text: String) -> Result<Self> {
        let digits = text
            .strip_prefix('#')
            .context("missing # in terminal color")?;
        ensure!(
            digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid terminal color {text}"
        );
        let [_, r, g, b] = u32::from_str_radix(digits, 16)?.to_be_bytes();
        Ok(Self([r, g, b]))
    }
}

/// Colors applied by a specific receiving terminal. Unspecified high
/// indices use the usual ANSI 256 color cube and gray ramp.
#[derive(Deserialize)]
pub(super) struct Palette {
    /// Default foreground.
    fg: Rgb,
    /// Default background.
    bg: Rgb,
    /// ANSI-16, or the full indexed palette.
    indexed: Vec<Rgb>,
}

impl Default for Palette {
    fn default() -> Self {
        Self {
            fg: Rgb(Color::White.rgb().into()),
            bg: Rgb(Color::Black.rgb().into()),
            indexed: Vec::new(),
        }
    }
}

impl Palette {
    /// Resolve an ANSI entry, including a custom terminal color.
    pub(super) fn indexed(&self, index: u8) -> [u8; 3] {
        self.indexed
            .get(usize::from(index))
            .map_or_else(|| Color::AnsiValue(index).rgb().into(), |color| color.0)
    }

    /// Default ink for a rule or monochrome text.
    pub(super) fn foreground(&self) -> [u8; 3] {
        self.fg.0
    }

    /// Terminal ground, independent of the adjacent text or image ID.
    pub(super) fn background(&self) -> [u8; 3] {
        self.bg.0
    }
}

/// The normal capture resolves text styles to RGB. Retain original indices
/// separately because adjacent identical RGB values may use different SGR.
#[derive(Deserialize)]
pub(super) struct Receiver {
    /// Colors of the measured terminal.
    pub(super) palette: Palette,
    /// False for a session with SGR colors disabled.
    color: bool,
    /// Row-major [foreground, background] indices, null for literal RGB.
    #[serde(default)]
    text_indices: Vec<[Option<u8>; 2]>,
}

impl Default for Receiver {
    fn default() -> Self {
        Self {
            palette: Palette::default(),
            color: true,
            text_indices: Vec::new(),
        }
    }
}

impl Receiver {
    /// Preserve explicit colors, including a Kitty placement's foreground ID.
    pub(super) fn text(&self, index: usize, fg: [u8; 3], bg: [u8; 3]) -> ([u8; 3], [u8; 3]) {
        if !self.color {
            return (self.palette.foreground(), self.palette.background());
        }
        let Some([ink, ground]) = self.text_indices.get(index) else {
            return (fg, bg);
        };
        (
            ink.map_or(fg, |i| self.palette.indexed(i)),
            ground.map_or(bg, |i| self.palette.indexed(i)),
        )
    }
}

/// A frame from the socket controller. Layout metadata is for the
/// independent checker. Never use it to infer a missing line.
#[derive(Deserialize)]
struct Envelope {
    /// Action that produced this frame.
    action: String,
    /// Publication of the acknowledged frame.
    frame_id: u64,
    /// Frame mode reported by the session.
    mode: String,
    /// Measured columns and rows.
    grid: [u32; 2],
    /// Exact integer width and height per cell.
    pitch: [u16; 2],
    /// Receiver colors, separate from resolved RGB.
    #[serde(flatten)]
    receiver: Receiver,
    /// The original public capture.
    capture: ScreenCapture,
}

impl Envelope {
    /// Reject inconsistent geometry before allocating the output or decoding
    /// image data. A clipped image is allowed to reference a larger placement.
    fn validate(&self) -> Result<()> {
        let capture = &self.capture;
        ensure!(
            self.frame_id > 0 && !self.action.is_empty(),
            "missing publication"
        );
        ensure!(
            matches!(self.mode.as_str(), "Glyphs" | "Gutters" | "Precise"),
            "unknown frame mode"
        );
        ensure!(
            self.grid == [capture.width, capture.height] && !self.grid.contains(&0),
            "capture grid mismatch"
        );
        ensure!(!self.pitch.contains(&0), "zero cell pitch");
        let count = RenderLimits::default().cell_count(Size::new(capture.width, capture.height))?;
        ensure!(
            matches!(self.receiver.palette.indexed.len(), 16 | 256),
            "expected 16 or 256 palette entries"
        );
        let indices = &self.receiver.text_indices;
        ensure!(
            indices.is_empty() || indices.len() == count,
            "palette map does not match grid"
        );
        ensure!(
            capture.rows.len() == capture.height as usize,
            "row count does not match grid"
        );
        for row in &capture.rows {
            let mut width = 0u32;
            for run in row {
                ensure!(
                    run.cells > 0 && run.cells <= capture.width - width,
                    "invalid text run"
                );
                width += run.cells;
            }
            ensure!(width == capture.width, "incomplete capture row");
        }
        for image in &capture.graphics {
            ensure!(
                (1..=MAX_PLACEHOLDER_DIM).contains(&image.cols)
                    && (1..=MAX_PLACEHOLDER_DIM).contains(&image.rows),
                "invalid graphic placement"
            );
        }
        Ok(())
    }
}

impl RenderCapture {
    /// Read one saved frame. No application, socket or display is needed.
    pub fn run(self) -> Result<()> {
        let input =
            File::open(&self.frame).with_context(|| format!("open {}", self.frame.display()))?;
        // Leave room for a full RGBA upload after zlib and base64 encoding.
        let limit = 128 * 1024 * 1024;
        ensure!(input.metadata()?.len() <= limit, "capture exceeds 128 MiB");
        let frame: Envelope = serde_json::from_reader(BufReader::new(input.take(limit)))?;
        frame.validate()?;
        let mut shot = Screenshot::new(ScreenshotOptions::default())?;
        shot.fit(frame.pitch)?;
        shot.receiver = frame.receiver;
        let image = shot.image(&frame.capture)?;
        image.save_with_format(&self.out, ImageFormat::Png)?;
        if let Some(path) = self.rgba {
            ensure!(path != self.out, "PNG and RGBA paths must differ");
            let mut out = BufWriter::new(File::create(path)?);
            for pixel in image.pixels() {
                let [r, g, b] = pixel.0;
                out.write_all(&[r, g, b, 255])?;
            }
            out.flush()?;
        }
        if !shot.missing.is_empty() {
            eprintln!("unverified glyphs: {:?}", shot.missing);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use canopy::{
        render::TermBuf,
        style::{AttrSet, ResolvedStyle},
    };
    use clap::Parser;
    use itty_protocol::{Color as Ink, Outside};
    use serde_json::{Value, json};

    use super::*;
    use crate::{Cli, Commands, screenshot::tests::rule};

    fn sample() -> Result<Value> {
        let style = ResolvedStyle::new(Color::White, Color::Black, AttrSet::default());
        let mut frame = TermBuf::new(Size::new(3, 1), ' ', style)?.capture();
        let mut bar = rule(768);
        bar.x = 2;
        bar.junction.y = 128;
        bar.junction.nw = Some(Outside::Default);
        bar.junction.ne = bar.junction.nw;
        bar.junction.color = Ink::Foreground;
        bar.junction.sw = Some(Outside::Palette(2));
        bar.junction.se = bar.junction.sw;
        frame.borders = vec![bar];
        Ok(json!({
            "action":"base","frame_id":4,"before_frame_id":3,
            "capture":frame,"grid":[3,1],"pitch":[17,37],"mode":"Precise",
            "color":true,"text_indices":[[null,null],[15,2],[null,null]],
            "palette":{"fg":"#aab8c8","bg":"#111213","indexed":vec!["#223344";16]}
        }))
    }

    #[test]
    fn cli_renders_the_same_calibrated_pixels_to_png_and_raw_rows() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let file = folder.path().join("frame.json");
        let png = folder.path().join("frame.png");
        let rgba = folder.path().join("frame.rgba");
        let mut data = sample()?;
        for (w, h) in [(9u32, 18u32), (17, 37), (19, 36)] {
            data["pitch"] = json!([w, h]);
            fs::write(&file, serde_json::to_vec(&data)?)?;
            let cli = Cli::try_parse_from([
                "canopyctl",
                "render-capture",
                file.to_str().unwrap(),
                "--out",
                png.to_str().unwrap(),
                "--rgba",
                rgba.to_str().unwrap(),
            ])?;
            let Commands::RenderCapture(args) = cli.command else {
                panic!("wrong subcommand")
            };
            args.run()?;
            let image = image::open(&png)?.into_rgba8();
            assert_eq!(image.dimensions(), (3 * w, h));
            assert_eq!(image.as_raw(), &fs::read(&rgba)?);
            // Cells 0 and 1 are one RGB run. Only the second used a palette
            // index.
            assert_eq!(image.get_pixel(0, 0).0, [0, 0, 0, 255]);
            assert_eq!(image.get_pixel(w, 0).0, [34, 51, 68, 255]);
            assert_eq!(image.get_pixel(2 * w, 0).0, [17, 18, 19, 255]);
            assert_eq!(image.get_pixel(2 * w, (h - 1) / 2).0, [170, 184, 200, 255]);
            assert_eq!(image.get_pixel(2 * w, h - 1).0, [34, 51, 68, 255]);
        }
        Ok(())
    }

    #[test]
    fn receiver_colors_do_not_leak_to_gallery_defaults() -> Result<()> {
        let mut data = sample()?;
        data["color"] = json!(false);
        data["palette"]["bg"] = json!("#e0e1e2");
        let frame: Envelope = serde_json::from_value(data)?;
        let mut shot = Screenshot::new(ScreenshotOptions::default())?;
        shot.fit(frame.pitch)?;
        let original = shot.image(&frame.capture)?;
        assert_eq!(original.get_pixel(17, 0).0, [0; 3]);
        assert_eq!(original.get_pixel(34, 0).0, [0; 3]);
        shot.receiver = frame.receiver;
        let mapped = shot.image(&frame.capture)?;
        assert_eq!(mapped.get_pixel(17, 0).0, [224, 225, 226]);
        assert_eq!(mapped.get_pixel(34, 0).0, [224, 225, 226]);
        Ok(())
    }

    #[test]
    fn inconsistent_calibrations_are_rejected_before_drawing() -> Result<()> {
        for (field, value) in [
            ("pitch", json!([0, 37])),
            ("grid", json!([2, 1])),
            ("mode", json!("unknown")),
            ("frame_id", json!(0)),
            ("text_indices", json!([[0, 0]])),
        ] {
            let mut data = sample()?;
            data[field] = value;
            let frame: Envelope = serde_json::from_value(data)?;
            assert!(frame.validate().is_err(), "{field}");
        }
        let mut data = sample()?;
        data["palette"]["fg"] = json!("#123");
        assert!(serde_json::from_value::<Envelope>(data).is_err());
        Ok(())
    }
}
