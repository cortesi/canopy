//! The box gym exercises incremental focus independently of geometry changes.

use canopy::{
    error::Result, geom::Size, input::key::Key, layout::FrameMode, testing::harness::Harness,
};

use crate::Demo;

#[test]
fn box_controls_preserve_focus_and_reset_the_layout() -> Result<()> {
    for mode in [FrameMode::Glyphs, FrameMode::Gutters, FrameMode::Precise] {
        let mut h = Harness::from_canopy(Demo::Box.build(false)?, Size::new(80, 24))?;
        h.canopy.set_frame_mode(mode);
        h.render()?;
        let focus = h.canopy.with_root_view(|c| c.focused_node()).unwrap();
        let start = h.buf().capture();
        assert!(h.tbuf().contains_text("Middle"));
        assert!(h.tbuf().contains_text("Double"));
        h.key(Key::parse_spec("Right")?)?;
        h.render()?;
        assert_ne!(h.canopy.with_root_view(|c| c.focused_node()), Some(focus));
        assert_ne!(start, h.buf().capture());
        for key in ["g", "w", "r", "f", "p", "l", "0"] {
            h.key(Key::parse_spec(key)?)?;
            h.render()?;
            let pane = h.find_nodes("**/columns/specimen")?;
            assert_eq!(pane.len(), 3);
            let selected = if key == "0" { 1 } else { 2 };
            assert_eq!(
                h.canopy.with_root_view(|c| c.focused_node()),
                Some(pane[selected])
            );
        }
        assert_eq!(start, h.buf().capture());
    }
    Ok(())
}
