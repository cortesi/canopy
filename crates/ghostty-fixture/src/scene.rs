//! Opaque image patches used by the live comparison. The independent client
//! in itty writes the same scenes with literal terminal sequences.

use std::sync::Arc;

use canopy::{
    Canopy, CanopyBuilder, Context, ViewContext, Widget,
    error::{Error, Result},
    geom::{Point, Rect},
    layout::{Direction, Layout},
    render::{GraphicId, GraphicPlacement, Render},
    style::Color,
};

use crate::modal;

/// Three different sizes exercise chunking, cropping and the local transport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Case {
    /// A noisy, clipped-off strip forces several compressed chunks below 16
    /// KiB.
    Direct,
    /// A small square letterboxed inside a tall placeholder rectangle.
    Layout,
    /// The pixel crop used by ImageView for manual zoom and pan.
    Source,
    /// A modal across four colored grounds and the edge of an image.
    Combined,
    /// Let the probe pick the fastest verified medium for a large upload.
    Auto,
}

impl Case {
    /// Resolve the runner's case name.
    pub fn parse(name: &str) -> Result<Self> {
        match name {
            "kitty-direct" => Ok(Self::Direct),
            "kitty-layout" => Ok(Self::Layout),
            "kitty-source" => Ok(Self::Source),
            "combined-modal" => Ok(Self::Combined),
            "kitty-auto" => Ok(Self::Auto),
            _ => Err(Error::Invalid(format!("unknown comparison case {name}"))),
        }
    }

    /// Width and height of the square RGBA texture.
    fn side(self) -> u32 {
        match self {
            Self::Direct => 60,
            Self::Layout | Self::Source | Self::Combined => 32,
            Self::Auto => 128,
        }
    }

    /// The direct scene exposes only the left half of its virtual placement.
    fn grid(self) -> (u32, u32) {
        match self {
            Self::Direct => (20, 10),
            Self::Combined => (12, 8),
            Self::Layout | Self::Source | Self::Auto => (16, 16),
        }
    }

    /// Build all four patches once per upload, retaining the buffer on pan.
    pub fn texture(self, replaced: bool) -> Arc<Vec<u8>> {
        let side = self.side();
        let mut bytes = Vec::new();
        let mut seed = 17_u32;
        for y in 0..side {
            for x in 0..side {
                let pixel = if self == Self::Combined {
                    if replaced {
                        [224, 64, 48, 255]
                    } else {
                        [32, 192, 96, 255]
                    }
                } else if replaced {
                    [208, 64, 192, 255]
                } else if self == Self::Direct && x >= 34 {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    let [_, red, green, blue] = seed.to_le_bytes();
                    [red, green, blue, 255]
                } else {
                    match (x < side / 2, y < side / 2) {
                        (true, true) => [224, 64, 48, 255],
                        (false, true) => [32, 192, 96, 255],
                        (true, false) => [48, 112, 224, 255],
                        (false, false) => [240, 192, 32, 255],
                    }
                };
                bytes.extend_from_slice(&pixel);
            }
        }
        Arc::new(bytes)
    }

    /// One uncropped texture at a caller-selected cell size.
    pub fn placement(self, id: GraphicId, cols: u32, rows: u32) -> GraphicPlacement {
        let side = self.side();
        GraphicPlacement {
            id,
            revision: 1,
            rgba: self.texture(false),
            width: side,
            height: side,
            cols,
            rows,
            src_x: 0,
            src_y: 0,
            src_width: side,
            src_height: side,
        }
    }
}

/// A mounted preview with one stable image ID throughout the session.
struct Preview {
    /// Geometry and upload policy selected by the case.
    case: Case,
    /// Full placement, independent of the clipped visible tiles.
    image: GraphicPlacement,
    /// Destination in screen cells. Absence drops the graphic from the frame.
    visible: Option<Rect>,
    /// First visible tile of the virtual placement.
    origin: Point,
    /// Mounted overlay and the ground it covers.
    modal: modal::Scene,
}

impl Preview {
    /// Begin with a blank screen until the first socket command.
    fn new(case: Case) -> Self {
        let (cols, rows) = case.grid();
        Self {
            case,
            image: case.placement(GraphicId::allocate(), cols, rows),
            visible: None,
            origin: Point::ZERO,
            modal: modal::Scene::default(),
        }
    }

    /// Change the view through ordinary widget updates. The terminal can
    /// recover the crop from each tile's row and column even after a scroll.
    fn change(&mut self, action: &str, ctx: &mut dyn Context) -> Result<()> {
        match (self.case, action) {
            (Case::Combined, "preview") => self.visible = Some(Rect::new(40, 9, 12, 8)),
            (Case::Combined, "video") | (Case::Layout, "replace") => {
                self.image.revision += 1;
                self.image.rgba = self.case.texture(true);
            }
            (Case::Combined, _) => self.modal.change(action, ctx)?,
            (Case::Direct, "place") => self.visible = Some(Rect::new(4, 3, 9, 10)),
            (Case::Source, "place") => {
                self.visible = Some(Rect::new(4, 1, 16, 16));
                self.image.src_x = 16;
                self.image.src_y = 16;
                self.image.src_width = 16;
                self.image.src_height = 16;
            }
            (Case::Source, "pan") => self.image.src_x = 0,
            (_, "place") => self.visible = Some(Rect::new(4, 1, 16, 16)),
            (Case::Layout, "crop") => {
                self.visible = Some(Rect::new(4, 5, 8, 8));
                self.origin = Point::new(0, 4);
            }
            (Case::Layout, "pan") => self.origin = Point::new(8, 4),
            (Case::Layout, "scroll") => {
                self.visible = Some(Rect::new(4, 5, 8, 4));
                self.origin = Point::new(8, 8);
            }
            (_, "delete") => self.visible = None,
            _ => return Err(Error::Invalid(format!("unknown preview action {action}"))),
        }
        Ok(())
    }
}

impl Widget for Preview {
    fn layout(&self) -> Layout {
        Layout::fill().direction(Direction::Stack)
    }

    fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        render.fill("background", ctx.view().view_rect_local(), ' ')?;
        if self.case == Case::Combined && self.visible.is_some() {
            self.modal.background(render)?;
        }
        if let Some(rect) = self.visible {
            render.put_image("background", rect, self.origin, self.image.clone())?;
        }
        Ok(())
    }
}

/// Use an opaque, fixed background so clearing any old tile has a known color.
pub fn app(case: Case) -> Result<Canopy> {
    let mut app = CanopyBuilder::new().build()?;
    app.style_mut()
        .rules()
        .bg(
            "background",
            Color::Rgb {
                r: 40,
                g: 44,
                b: 52,
            },
        )
        .apply();
    modal::styles(&mut app);
    app.replace_root(Preview::new(case))?;
    Ok(app)
}

/// Apply one action to the actual mounted widget, retaining the diff history.
pub fn update(app: &mut Canopy, action: &str) -> Result<u32> {
    if !app.graphics().kitty_placeholders {
        return Err(Error::Invalid(
            "the terminal probe did not enable Kitty placeholders".into(),
        ));
    }
    let root = app.root_id();
    app.with_root_context(|ctx| {
        ctx.with_widget_mut(root, |preview: &mut Preview, ctx| {
            preview.change(action, ctx)?;
            Ok(preview.image.id.get())
        })
    })
}

#[cfg(test)]
mod tests {
    use canopy::{
        geom::Size,
        render::{GraphicsCapabilities, PLACEHOLDER_CHAR},
        testing::harness::Harness,
    };

    use super::*;

    #[test]
    fn source_pan_only_moves_the_crop() -> Result<()> {
        let mut fixture = Harness::from_canopy(app(Case::Source)?, Size::new(80, 24))?;
        fixture.canopy.set_graphics(GraphicsCapabilities {
            kitty_placeholders: true,
            cell_pixels: Some((18, 36)),
        });
        update(&mut fixture.canopy, "place")?;
        fixture.render()?;
        let mut expected = fixture.buf().graphics()[0].clone();
        let cells = fixture.buf().cells().to_vec();
        assert_eq!(
            (
                expected.src_x,
                expected.src_y,
                expected.src_width,
                expected.src_height
            ),
            (16, 16, 16, 16)
        );
        update(&mut fixture.canopy, "pan")?;
        fixture.render()?;
        expected.src_x = 0;
        assert_eq!(fixture.buf().graphics()[0], expected);
        assert_eq!(fixture.buf().cells(), cells);
        Ok(())
    }

    #[test]
    fn observed_tiles_and_upload_identity_follow_the_mounted_widget() -> Result<()> {
        let mut fixture = Harness::from_canopy(app(Case::Layout)?, Size::new(80, 24))?;
        assert!(update(&mut fixture.canopy, "place").is_err());
        fixture.canopy.set_graphics(GraphicsCapabilities {
            kitty_placeholders: true,
            cell_pixels: Some((18, 36)),
        });
        let id = update(&mut fixture.canopy, "place")?;
        fixture.render()?;
        let original = fixture.buf().graphics()[0].clone();
        assert_eq!(original.id.get(), id);
        assert_eq!((original.cols, original.rows), (16, 16));
        for (step, count, marks) in [
            ("crop", 64, "\u{0312}\u{0305}"),
            ("pan", 64, "\u{0312}\u{0346}"),
            ("scroll", 32, "\u{0346}\u{0346}"),
        ] {
            assert_eq!(update(&mut fixture.canopy, step)?, id);
            fixture.render()?;
            let buffer = fixture.buf();
            assert_eq!(
                buffer
                    .cells()
                    .iter()
                    .filter(|c| c.ch == PLACEHOLDER_CHAR)
                    .count(),
                count
            );
            assert_eq!(buffer.get(Point::new(4, 5)).unwrap().suffix, marks);
            assert_eq!(buffer.graphics()[0], original);
            assert!(Arc::ptr_eq(&buffer.graphics()[0].rgba, &original.rgba));
        }
        assert_eq!(update(&mut fixture.canopy, "replace")?, id);
        fixture.render()?;
        let replaced = &fixture.buf().graphics()[0];
        assert_eq!(replaced.revision, original.revision + 1);
        assert_eq!(replaced.rgba[..4], [208, 64, 192, 255]);
        update(&mut fixture.canopy, "delete")?;
        fixture.render()?;
        assert!(fixture.buf().graphics().is_empty());
        assert!(fixture.buf().cells().iter().all(|cell| cell.ch == ' '));
        Ok(())
    }
}
