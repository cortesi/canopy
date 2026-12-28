use std::{fmt, ops::Range};

use crate::{
    NodeId,
    error::ParseError,
    geom::{PointI32, Rect},
    input::key,
    layout::ScrollAxis,
};

/// An abstract specification for a mouse action.
#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub struct Mouse {
    /// Mouse action type.
    pub action: Action,
    /// Mouse button.
    pub button: Button,
    /// Keyboard modifiers.
    pub modifiers: key::Mods,
}

/// Mouse button codes.
#[derive(Debug, PartialOrd, PartialEq, Eq, Clone, Copy, Hash)]
pub enum Button {
    /// Left mouse button.
    Left,
    /// Right mouse button.
    Right,
    /// Middle mouse button.
    Middle,
    /// No button (for move/scroll).
    None,
}

/// Mouse action kinds.
#[derive(Debug, PartialOrd, PartialEq, Eq, Clone, Copy, Hash)]
pub enum Action {
    /// Button press.
    Down,
    /// Button release.
    Up,
    /// Mouse drag with button held.
    Drag,
    /// Mouse moved without button.
    Moved,
    /// Scroll wheel down.
    ScrollDown,
    /// Scroll wheel up.
    ScrollUp,
    /// Horizontal scroll left.
    ScrollLeft,
    /// Horizontal scroll right.
    ScrollRight,
    /// The pointer left the node. The router sends it to the node under the
    /// last mouse event, and to each ancestor that does not hold the node
    /// under the new one, when the pointer moves on. A focus loss of the
    /// terminal sends it to every node under the pointer. It does not bubble
    /// and runs no binding.
    Leave,
}

/// Cells one wheel step scrolls.
const WHEEL_STEP: i32 = 3;

impl Action {
    /// Return the scroll offset one wheel step requests, or `None` for
    /// actions that do not scroll.
    ///
    /// Positive values move the view down or right.
    pub fn scroll_delta(self) -> Option<PointI32> {
        let (x, y) = match self {
            Self::ScrollUp => (0, -WHEEL_STEP),
            Self::ScrollDown => (0, WHEEL_STEP),
            Self::ScrollLeft => (-WHEEL_STEP, 0),
            Self::ScrollRight => (WHEEL_STEP, 0),
            Self::Down | Self::Up | Self::Drag | Self::Moved | Self::Leave => return None,
        };
        Some(PointI32 { x, y })
    }

    /// Is this a button-driven action?
    fn is_button(&self) -> bool {
        match self {
            Self::Down => true,
            Self::Up => true,
            Self::Drag => true,
            Self::Moved => false,
            Self::ScrollUp => false,
            Self::ScrollDown => false,
            Self::ScrollLeft => false,
            Self::ScrollRight => false,
            Self::Leave => false,
        }
    }
}

impl From<MouseEvent> for Mouse {
    fn from(o: MouseEvent) -> Self {
        Self {
            action: o.action,
            modifiers: o.modifiers,
            button: o.button,
        }
    }
}

impl Mouse {
    /// Parse a mouse specification such as `ScrollUp` or `ctrl-LeftDown`.
    ///
    /// Modifiers separate with `-` or `+`, as they do for a key, so the label
    /// [`Display`](fmt::Display) writes parses back to the same spec. `Leave`
    /// runs no binding, so it is not a spec.
    pub fn parse_spec(spec: &str) -> Result<Self, ParseError> {
        let (modifiers, body) = key::parse_spec_parts(spec).map_err(ParseError::new)?;

        let lower = body.to_ascii_lowercase();
        if lower.ends_with("leave") {
            return Err(ParseError::new(format!(
                "{spec}: the pointer leaving a node runs no binding"
            )));
        }
        let action = [
            ("scrollright", Action::ScrollRight),
            ("scrollleft", Action::ScrollLeft),
            ("scrolldown", Action::ScrollDown),
            ("scrollup", Action::ScrollUp),
            ("moved", Action::Moved),
            ("drag", Action::Drag),
            ("down", Action::Down),
            ("up", Action::Up),
        ]
        .into_iter()
        .find_map(|(suffix, action)| lower.ends_with(suffix).then_some((suffix, action)))
        .ok_or_else(|| ParseError::new(format!("unknown mouse action: {spec}")))?;

        let button = match &body[..body.len() - action.0.len()] {
            "" => {
                if action.1.is_button() {
                    Button::Left
                } else {
                    Button::None
                }
            }
            prefix if prefix.eq_ignore_ascii_case("left") => Button::Left,
            prefix if prefix.eq_ignore_ascii_case("right") => Button::Right,
            prefix if prefix.eq_ignore_ascii_case("middle") => Button::Middle,
            other => return Err(ParseError::new(format!("unknown mouse button: {other}"))),
        };

        Ok(Self {
            action: action.1,
            button,
            modifiers,
        })
    }
}

impl fmt::Display for Mouse {
    /// Write the spec that [`Mouse::parse_spec`] reads back, such as
    /// `Ctrl+LeftDown`.
    ///
    /// One label serves bindings, help, and script output, so it holds to the
    /// spelling a binding is written in. It carries no space, which lets help
    /// separate several inputs with one.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.modifiers != key::Empty {
            write!(f, "{}+", self.modifiers)?;
        }
        // A wheel or a move has no button, and naming `None` would not parse.
        if !matches!(self.button, Button::None) {
            write!(f, "{:?}", self.button)?;
        }
        write!(f, "{:?}", self.action)
    }
}

/// Host color policy and cell dimensions for frame rendering.
///
/// Headless sessions use the 17 × 37 reference pitch when no dimensions
/// are supplied. A live session without a measured pitch uses glyphs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FrameFeatures {
    /// Palette and RGB colors are available.
    pub color: bool,
    /// Exact cell width and height in device pixels, when known.
    pub pitch: Option<(u16, u16)>,
}

impl Default for FrameFeatures {
    fn default() -> Self {
        Self {
            color: true,
            pitch: None,
        }
    }
}

/// An interactive scrollbar interval in screen coordinates.
///
/// A clipped or partially covered scrollbar may have several exposed
/// intervals. Each one keeps the full logical geometry for thumb math.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScrollTrack {
    /// Widget that routes the gesture.
    pub owner: NodeId,
    /// Descendant whose canvas scrolls.
    pub target: NodeId,
    /// Direction of scrolling.
    pub axis: ScrollAxis,
    /// Column of a vertical edge or row of a horizontal edge.
    pub edge: u32,
    /// Full-cell hit area for a gutter or glyph track.
    pub gutter: Option<Rect>,
    /// First logical cell along the axis.
    pub start: u32,
    /// Logical length in cells.
    pub len: u32,
    /// First exposed half cell, measured from the top or left of the screen.
    pub exposed_start: u32,
    /// Exclusive end of the exposed interval in half cells.
    pub exposed_end: u32,
    /// First cell of the thumb, measured from the top or left of the screen.
    pub thumb_start: u32,
    /// Thumb length in cells.
    pub thumb_len: u32,
    /// Steps per cell along the track. Glyph tracks use one.
    pub thumb_pitch: u32,
    /// Unoccupied steps at the start of the thumb's first cell.
    pub thumb_lead: u32,
    /// Unoccupied steps at the end of the thumb's last cell.
    pub thumb_trail: u32,
    /// Whether only the thumb takes a press.
    pub thumb_only: bool,
}

impl ScrollTrack {
    /// Occupied steps measured from the beginning of the logical track.
    pub fn thumb_steps(&self) -> Range<u32> {
        let first = self.thumb_start.saturating_sub(self.start);
        let start = first
            .saturating_mul(self.thumb_pitch)
            .saturating_add(self.thumb_lead);
        let end = first
            .saturating_add(self.thumb_len)
            .saturating_mul(self.thumb_pitch)
            .saturating_sub(self.thumb_trail);
        start..end
    }
}

/// The scrollbar selected before routing a mouse event to its owner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrackHit {
    /// Selected logical track and exposed interval.
    pub track: ScrollTrack,
    /// Cell along the full track, zero at its logical start.
    pub position: u32,
}

/// Device-pixel position within the cell containing a mouse event.
///
/// The origin is the upper left pixel. A terminal report carries the
/// cell pitch at the time of decoding, including on a captured drag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellOffset {
    /// Horizontal pixel, in `0..width`.
    pub x: u16,
    /// Vertical pixel, in `0..height`.
    pub y: u16,
    /// Width of a cell in pixels.
    pub width: u16,
    /// Height of a cell in pixels.
    pub height: u16,
}

/// A mouse input event. This has the same fields as the `Mouse` event
/// specification, but also includes a location.
#[derive(Debug, Clone, Copy)]
pub struct MouseEvent {
    /// Position within the cell, or its center for ordinary cell input.
    pub offset: Option<CellOffset>,
    /// Mouse action type.
    pub action: Action,
    /// Mouse button.
    pub button: Button,
    /// Keyboard modifiers.
    pub modifiers: key::Mods,
    /// Cursor location.
    ///
    /// Incoming events carry screen coordinates. Events delivered to a widget
    /// are relative to its content origin, before scroll. The location is
    /// signed: a point in padding above or left of the content is negative, and
    /// a captured event may lie anywhere. Use [`View::outer_point`],
    /// [`View::viewport_point`], or [`View::content_point`] to find the cell
    /// under the pointer in the space the widget paints.
    ///
    /// [`View::outer_point`]: crate::layout::View::outer_point
    /// [`View::viewport_point`]: crate::layout::View::viewport_point
    /// [`View::content_point`]: crate::layout::View::content_point
    pub location: PointI32,
}

impl MouseEvent {
    /// Project the center of the reported pixel onto one cell of a scroll
    /// track. A cell-only report points to the center of the cell.
    pub fn track_step(&self, axis: ScrollAxis, pitch: u32) -> u32 {
        let Some(offset) = self.offset else {
            return pitch / 2;
        };
        let (at, size) = match axis {
            ScrollAxis::Vertical => (offset.y, offset.height),
            ScrollAxis::Horizontal => (offset.x, offset.width),
        };
        if at >= size {
            return pitch / 2;
        }
        ((2 * u64::from(at) + 1) * u64::from(pitch) / (2 * u64::from(size))) as u32
    }
}

#[cfg(test)]
mod tests {
    use proptest::{prelude::*, test_runner::TestCaseResult};

    use crate::{error::Result, input::mouse::*};

    fn spec(action: Action, button: Button, modifiers: key::Mods) -> Mouse {
        Mouse {
            action,
            button,
            modifiers,
        }
    }

    #[test]
    fn leave_prints_as_a_mouse_action_and_is_not_a_binding_spec() {
        let error = Mouse::parse_spec("Leave").expect_err("no binding");
        assert!(error.to_string().contains("runs no binding"), "{error}");
        let spec = spec(Action::Leave, Button::None, key::Empty);
        assert_eq!(spec.to_string(), "Leave", "a trace names it");
        assert_eq!(Action::Leave.scroll_delta(), None);
    }

    #[test]
    fn mouse_event_converts_to_a_spec() {
        let event = MouseEvent {
            offset: None,
            action: Action::Drag,
            button: Button::Middle,
            modifiers: key::Shift,
            location: PointI32 { x: 3, y: 4 },
        };
        assert_eq!(
            Mouse::from(event),
            spec(Action::Drag, Button::Middle, key::Shift)
        );
    }

    #[test]
    fn parse_specs() -> Result<()> {
        assert_eq!(
            Mouse::parse_spec("ScrollUp"),
            Ok(spec(Action::ScrollUp, Button::None, key::Empty))
        );
        assert_eq!(
            Mouse::parse_spec("ctrl-LeftDown"),
            Ok(spec(Action::Down, Button::Left, key::Ctrl))
        );
        assert_eq!(
            Mouse::parse_spec("shift-MiddleDrag"),
            Ok(spec(Action::Drag, Button::Middle, key::Shift))
        );
        assert!(Mouse::parse_spec("ctrl-nope").is_err());
        Ok(())
    }

    #[test]
    fn the_label_parses_back_to_the_spec_it_names() -> Result<()> {
        for mouse in [
            spec(Action::ScrollUp, Button::None, key::Empty),
            spec(Action::Moved, Button::None, key::Shift),
            spec(Action::Down, Button::Left, key::Empty),
            spec(Action::Drag, Button::Middle, key::Ctrl + key::Shift),
            spec(Action::Up, Button::Right, key::Alt),
        ] {
            let label = mouse.to_string();
            assert!(
                !label.contains(' '),
                "a label carries no space, got {label:?}"
            );
            assert_eq!(Mouse::parse_spec(&label), Ok(mouse), "round trip {label:?}");
        }
        assert_eq!(
            spec(Action::Down, Button::Left, key::Ctrl).to_string(),
            "Ctrl+LeftDown"
        );
        assert_eq!(
            spec(Action::ScrollDown, Button::None, key::Empty).to_string(),
            "ScrollDown"
        );
        Ok(())
    }

    /// A mouse spec in the shape a keymap writes: modifiers, separators, a
    /// button, and an action.
    fn mouse_spec() -> impl Strategy<Value = String> {
        let modifier = prop::sample::select(vec!["ctrl", "Alt", "shift", "hyper", ""]);
        let separator = prop::sample::select(vec!["-", "+", " "]);
        let button = prop::sample::select(vec!["", "Left", "right", "Middle", "None", "x"]);
        let action = prop::sample::select(vec![
            "Down",
            "up",
            "Drag",
            "Moved",
            "ScrollUp",
            "scrolldown",
            "ScrollLeft",
            "ScrollRight",
            "Leave",
            "Click",
            "",
        ]);
        (
            prop::collection::vec((modifier, separator), 0..3),
            button,
            action,
        )
            .prop_map(|(mods, button, action)| {
                let mut spec = String::new();
                for (modifier, separator) in mods {
                    spec.push_str(modifier);
                    spec.push_str(separator);
                }
                spec + button + action
            })
    }

    /// `spec` parses without a panic, and a mouse spec it parses to prints a
    /// spec that parses back to the same value.
    fn round_trips(spec: &str) -> TestCaseResult {
        if let Ok(mouse) = Mouse::parse_spec(spec) {
            let printed = mouse.to_string();
            prop_assert_eq!(
                Mouse::parse_spec(&printed).ok(),
                Some(mouse),
                "{:?} printed {:?}",
                spec,
                printed
            );
        }
        Ok(())
    }

    proptest! {
        #[test]
        fn an_arbitrary_mouse_spec_parses_or_fails_and_prints_back(spec in any::<String>()) {
            round_trips(&spec)?;
        }

        #[test]
        fn a_keymap_shaped_mouse_spec_parses_or_fails_and_prints_back(spec in mouse_spec()) {
            round_trips(&spec)?;
        }
    }
}
