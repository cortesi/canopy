//! Stock frame patterns through repaint, resize and screen changes.

use canopy::{
    error::Result,
    geom::Size,
    layout::{Direction, FrameMode, Layout, LayoutOverride},
    runtime::TurnInput,
    style::Color,
    testing::harness::Harness,
};
use itty_protocol::Style;

use super::{PITCH, Replay};
use crate::{Container, Frame, FrameSpec, Pattern, Text};

#[test]
fn all_patterns_survive_resize_and_screen_switch() -> Result<()> {
    let size = Size::new(80, 24);
    let mut h = Harness::builder(Container::new(
        Layout::fill().direction(Direction::Row).gap(1),
    ))
    .size(size.w, size.h)
    .frame_mode(FrameMode::Precise)
    .build()?;
    let mut features = h.canopy.frame_features();
    features.pitch = Some(PITCH);
    h.canopy.set_frame_features(features);
    h.canopy.with_root_context(|ctx| {
        for (title, pattern) in [
            ("Solid", Pattern::Solid),
            ("Double", Pattern::Double),
            ("Dashed", Pattern::Dashed),
            ("Dotted", Pattern::Dotted),
        ] {
            let mut spec = FrameSpec::outline("sample");
            spec.fill = Some("pane/background".into());
            spec.set_outline("sample", 48)?;
            spec.pattern = pattern;
            let frame = ctx.add_child(ctx.node_id(), Frame::from_spec(spec)?)?;
            let body = ctx.add_child(frame, Text::new(title))?;
            ctx.set_layout_override(body, LayoutOverride::fill())?;
        }
        Ok(())
    })?;
    let mut replay = Replay::new(size);
    let check = |r: &Replay| {
        let mut styles: Vec<_> = r
            .peer
            .visible_borders()
            .iter()
            .filter(|cell| cell.row == 0)
            .map(|cell| cell.set.junction.unwrap().style)
            .collect();
        styles.dedup();
        assert_eq!(
            styles,
            [Style::Solid, Style::Double, Style::Dashed, Style::Dotted]
        );
    };
    replay.draw(&mut h, "all patterns", TurnInput::Prepare)?;
    check(&replay);
    h.canopy
        .style_mut()
        .rules()
        .fg("sample", Color::White)
        .bg("pane/background", Color::Black)
        .apply();
    replay.resize(&mut h, Size::new(45, 9))?;
    replay.draw(&mut h, "small monochrome patterns", TurnInput::Prepare)?;
    check(&replay);
    assert!(replay.draw(&mut h, "idle", TurnInput::Wake)?.is_empty());
    replay.resume(&mut h)?;
    check(&replay);
    Ok(())
}
