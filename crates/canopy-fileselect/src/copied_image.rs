//! The image that a copy puts on the clipboard, at its own size.

use std::{io, path::Path};

use canopy::{desktop::Clip, geom::Size};
use canopy_widgets::image::{ImageReader, Limits, RgbaImage};

/// Longest side of an image decoded for the clipboard, in pixels.
const IMAGE_SIDE_LIMIT: u32 = 16_384;

/// Return the image that the file at `path` holds as decoded pixels, so it
/// pastes as a picture.
pub(crate) fn read(path: &Path) -> io::Result<Clip> {
    let image = decode(path)?;
    Ok(Clip::Image {
        width: image.width(),
        height: image.height(),
        rgba: image.into_raw(),
    })
}

/// Decode the image a file holds as RGBA pixels, within bounds on its size.
fn decode(path: &Path) -> io::Result<RgbaImage> {
    // A drawing keeps its own size, within Canopy's preview edge.
    if canopy_widgets::is_svg_path(path) {
        let bounds = Size::new(IMAGE_SIDE_LIMIT, IMAGE_SIDE_LIMIT);
        return canopy_widgets::read_preview(path, bounds).map_err(io::Error::other);
    }
    let mut reader = ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(IMAGE_SIDE_LIMIT);
    limits.max_image_height = Some(IMAGE_SIDE_LIMIT);
    reader.limits(limits);
    let image = reader.decode().map_err(io::Error::other)?;
    Ok(image.into_rgba8())
}

#[cfg(test)]
mod tests {
    use std::{fs, path::PathBuf};

    use super::*;

    #[test]
    fn an_image_decodes_to_rgba_and_a_non_image_fails() -> anyhow::Result<()> {
        let testdata = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("testdata");
        let image = decode(&testdata.join("tree/swatch.png"))?;
        assert!(image.width() > 0 && image.height() > 0);
        assert_eq!(
            image.as_raw().len(),
            (image.width() * image.height() * 4) as usize
        );
        let not_image = tempfile::NamedTempFile::with_suffix(".png")?;
        fs::write(not_image.path(), "text")?;
        assert!(decode(not_image.path()).is_err());
        let drawing = decode(&testdata.join("markdown/images/diagram.svg"))?;
        assert_eq!(drawing.dimensions(), (120, 60));
        Ok(())
    }
}
