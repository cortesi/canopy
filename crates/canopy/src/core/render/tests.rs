//! Tests for the render surface.

use super::*;
use crate::{
    buf,
    style::{AttrSet, Color, PartialStyle, StyleManager, StyleMap},
    testing::buf::BufTest,
    text::{Span, SpanLine},
};

/// Offscreen render target sized to one clip rectangle.
struct TestTarget {
    /// Style rules resolved during rendering.
    stylemap: StyleMap,
    /// Layer stack shared across operations.
    style: StyleManager,
    /// Destination buffer.
    buf: TermBuf,
    /// Visible rectangle in canvas coordinates.
    clip: geom::Rect,
}

impl TestTarget {
    fn new(clip: geom::Rect) -> Self {
        let buf = TermBuf::new(
            (clip.w, clip.h),
            '\0',
            ResolvedStyle::new(Color::White, Color::Black, AttrSet::default()),
        )
        .expect("test render target should allocate");
        Self {
            stylemap: StyleMap::new(),
            style: StyleManager::new(),
            buf,
            clip,
        }
    }

    /// Run one operation against a renderer bound to this target.
    fn render<R>(&mut self, f: impl FnOnce(&mut Render<'_>) -> R) -> R {
        let mut render = Render::new(
            &self.stylemap,
            &mut self.style,
            &mut self.buf,
            self.clip,
            geom::Point::ZERO,
        );
        f(&mut render)
    }

    /// Resolve the default style through this target's style manager.
    fn default_style(&self) -> ResolvedStyle {
        self.style
            .get(&self.stylemap, "")
            .resolve_solid()
            .expect("default style resolves to solid colors")
    }

    fn assert_matches(&self, expected: &[&str]) {
        BufTest::new(&self.buf).assert_matches(expected);
    }
}

#[test]
fn test_part_render_fill_within_bounds() {
    let mut target = TestTarget::new(geom::Rect::new(5, 5, 10, 10));

    // Fill entirely within the render rectangle
    target
        .render(|r| r.fill("default", geom::Rect::new(6, 6, 3, 3), '#'))
        .unwrap();

    // Check that the buffer was filled correctly (adjusted to buffer
    // coordinates)
    target.assert_matches(buf!(
        "XXXXXXXXXX"
        "X###XXXXXX"
        "X###XXXXXX"
        "X###XXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
    ));
}

#[test]
fn test_part_render_fill_partial_overlap() {
    let mut target = TestTarget::new(geom::Rect::new(5, 5, 10, 10));

    // Fill that partially overlaps the render rectangle
    target
        .render(|r| r.fill("default", geom::Rect::new(3, 3, 5, 5), '#'))
        .unwrap();

    // Should only show the part that overlaps with render rect
    target.assert_matches(buf!(
        "###XXXXXXX"
        "###XXXXXXX"
        "###XXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
    ));

    // Fill that starts inside but extends beyond render rect
    target
        .render(|r| r.fill("default", geom::Rect::new(10, 10, 8, 8), 'Y'))
        .unwrap();

    target.assert_matches(buf!(
        "###XXXXXXX"
        "###XXXXXXX"
        "###XXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXYYYYY"
        "XXXXXYYYYY"
        "XXXXXYYYYY"
        "XXXXXYYYYY"
        "XXXXXYYYYY"
    ));
}

#[test]
fn test_part_render_fill_outside_render_rect() {
    let mut target = TestTarget::new(geom::Rect::new(5, 5, 10, 10));

    // Fill completely outside the render rectangle but within canvas
    target
        .render(|r| r.fill("default", geom::Rect::new(0, 0, 3, 3), '#'))
        .unwrap(); // Should succeed but not affect the buffer

    // Another test outside render rect
    target
        .render(|r| r.fill("default", geom::Rect::new(16, 16, 3, 3), 'Y'))
        .unwrap();

    // Buffer should remain unchanged (all NULL)
    target.assert_matches(buf!(
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
        "XXXXXXXXXX"
    ));
}

#[test]
fn test_shared_render_clips_to_canvas_rect() {
    let stylemap = StyleMap::new();
    let mut style_manager = StyleManager::new();
    let default_style = style_manager
        .get(&stylemap, "")
        .resolve_solid()
        .expect("default style resolves to solid colors");
    let mut target = TermBuf::new(geom::Size::new(6, 4), '\0', default_style)
        .expect("test render target should allocate");

    let clip = geom::Rect::new(2, 1, 2, 2);
    let screen_origin = geom::Point { x: 3, y: 0 };
    {
        let mut render = Render::new(
            &stylemap,
            &mut style_manager,
            &mut target,
            clip,
            screen_origin,
        );
        render
            .fill("default", geom::Rect::new(0, 0, 6, 4), '#')
            .unwrap();
        render
            .text("default", geom::Line::new(1, 2, 4), "abcd")
            .unwrap();
    }

    BufTest::new(&target).assert_matches(buf!(
        "XXX##X"
        "XXXbcX"
        "XXXXXX"
        "XXXXXX"
    ));
}

#[test]
fn put_grapheme_clips_wide_glyphs_atomically() {
    let mut target = TestTarget::new(geom::Rect::new(0, 0, 2, 1));
    let style = target.default_style();

    target
        .render(|r| r.put_grapheme(style, geom::Point { x: 1, y: 0 }, "界"))
        .unwrap();
    target.assert_matches(buf!("XX"));

    target
        .render(|r| r.put_grapheme(style, geom::Point { x: 0, y: 0 }, "界"))
        .unwrap();
    target.assert_matches(buf!("界X"));
}

#[test]
fn fill_draws_the_parts_of_a_frame() {
    let mut target = TestTarget::new(geom::Rect::new(5, 5, 10, 10));

    let frame = geom::FrameRects::new(geom::Rect::new(6, 6, 8, 8), 1);
    for part in [frame.top, frame.left, frame.right, frame.bottom] {
        target.render(|r| r.fill("default", part, '#')).unwrap();
    }

    target.assert_matches(buf!(
        "XXXXXXXXXX"
        "XX######XX"
        "X#XXXXXX#X"
        "X#XXXXXX#X"
        "X#XXXXXX#X"
        "X#XXXXXX#X"
        "X#XXXXXX#X"
        "X#XXXXXX#X"
        "XX######XX"
        "XXXXXXXXXX"
    ));
}

/// One text-rendering case: a clip rectangle, a line, and the expected buffer.
struct TextCase {
    /// Case name reported on failure.
    name: &'static str,
    /// Visible rectangle in canvas coordinates.
    clip: geom::Rect,
    /// Line the text is drawn on, in canvas coordinates.
    line: geom::Line,
    /// Text drawn on the line.
    text: &'static str,
    /// Expected buffer contents.
    expected: &'static [&'static str],
}

impl TextCase {
    fn run(&self) {
        let mut target = TestTarget::new(self.clip);
        target
            .render(|r| r.text("default", self.line, self.text))
            .unwrap();
        BufTest::new(&target.buf).assert_matches_with_context(self.expected, Some(self.name));
    }
}

/// Build a line at `(x, y)` with the given width.
fn line(x: u32, y: u32, w: u32) -> geom::Line {
    geom::Line {
        tl: geom::Point { x, y },
        w,
    }
}

#[test]
fn text_truncates_pads_and_clips() {
    let clip = geom::Rect::new(0, 0, 5, 5);
    let cases = [
        TextCase {
            name: "full line",
            clip,
            line: line(0, 1, 5),
            text: "Hello",
            expected: buf!("XXXXX" "Hello" "XXXXX" "XXXXX" "XXXXX"),
        },
        TextCase {
            name: "overflow",
            clip,
            line: line(0, 0, 5),
            text: "Hello World",
            expected: buf!("Hello" "XXXXX" "XXXXX" "XXXXX" "XXXXX"),
        },
        TextCase {
            name: "truncation",
            clip,
            line: line(0, 0, 2),
            text: "Hello World",
            expected: buf!("HeXXX" "XXXXX" "XXXXX" "XXXXX" "XXXXX"),
        },
        TextCase {
            name: "zero width",
            clip,
            line: line(0, 0, 0),
            text: "Hello World",
            expected: buf!("XXXXX" "XXXXX" "XXXXX" "XXXXX" "XXXXX"),
        },
        TextCase {
            name: "padding",
            clip,
            line: line(0, 2, 5),
            text: "Hi",
            expected: buf!("XXXXX" "XXXXX" "Hi   " "XXXXX" "XXXXX"),
        },
        TextCase {
            name: "below the clip",
            clip,
            line: line(0, 5, 5),
            text: "Hi",
            expected: buf!("XXXXX" "XXXXX" "XXXXX" "XXXXX" "XXXXX"),
        },
        TextCase {
            name: "past the end of its rectangle",
            clip,
            line: geom::Rect::new(0, 0, 5, 2).line(2),
            text: "Hi",
            expected: buf!("XXXXX" "XXXXX" "XXXXX" "XXXXX" "XXXXX"),
        },
        TextCase {
            name: "right of the clip",
            clip,
            line: line(10, 0, 5),
            text: "Hi",
            expected: buf!("XXXXX" "XXXXX" "XXXXX" "XXXXX" "XXXXX"),
        },
    ];
    for case in &cases {
        case.run();
    }
}

#[test]
fn text_clips_against_an_offset_clip_rect() {
    let clip = geom::Rect::new(5, 2, 10, 5);
    let cases = [
        TextCase {
            name: "text starts before the clip",
            clip,
            line: line(0, 2, 15),
            text: "01234567890123456789",
            expected: buf!(
                "5678901234"
                "XXXXXXXXXX"
                "XXXXXXXXXX"
                "XXXXXXXXXX"
                "XXXXXXXXXX"
            ),
        },
        TextCase {
            name: "text extends past the clip",
            clip,
            line: line(10, 3, 10),
            text: "01234567890",
            expected: buf!(
                "XXXXXXXXXX"
                "XXXXX01234"
                "XXXXXXXXXX"
                "XXXXXXXXXX"
                "XXXXXXXXXX"
            ),
        },
        TextCase {
            name: "a wide character cut by the clip's left edge",
            clip,
            line: line(4, 4, 4),
            text: "界ab",
            expected: buf!(
                "XXXXXXXXXX"
                "XXXXXXXXXX"
                " abXXXXXXX"
                "XXXXXXXXXX"
                "XXXXXXXXXX"
            ),
        },
        TextCase {
            name: "text inside the clip",
            clip,
            line: line(7, 3, 5),
            text: "Hello",
            expected: buf!(
                "XXXXXXXXXX"
                "XXHelloXXX"
                "XXXXXXXXXX"
                "XXXXXXXXXX"
                "XXXXXXXXXX"
            ),
        },
    ];
    for case in &cases {
        case.run();
    }
}

#[test]
fn test_part_render_multiple_rectangles() {
    // Clipping is relative to the render rect, wherever it sits on the canvas.
    let positions = [
        geom::Rect::new(0, 0, 10, 10),
        geom::Rect::new(10, 10, 10, 10),
        geom::Rect::new(20, 20, 10, 10),
    ];

    for render_rect in positions {
        let mut target = TestTarget::new(render_rect);

        // Fill within the specific render rect, then outside the canvas.
        let fill_rect = geom::Rect::new(render_rect.tl.x + 1, render_rect.tl.y + 1, 5, 5);
        target
            .render(|r| r.fill("default", fill_rect, '#'))
            .unwrap();
        target
            .render(|r| r.fill("default", geom::Rect::new(40, 40, 5, 5), 'Y'))
            .unwrap();

        target.assert_matches(buf!(
            "XXXXXXXXXX"
            "X#####XXXX"
            "X#####XXXX"
            "X#####XXXX"
            "X#####XXXX"
            "X#####XXXX"
            "XXXXXXXXXX"
            "XXXXXXXXXX"
            "XXXXXXXXXX"
            "XXXXXXXXXX"
        ));
    }
}

/// A target of one row, `width` columns wide, with the rules of a row on a
/// blue ground and a green part on a red one.
fn row_target(width: u32) -> TestTarget {
    let mut target = TestTarget::new(geom::Rect::new(0, 0, width, 1));
    target
        .stylemap
        .rules()
        .style("row", PartialStyle::new().bg(Color::Blue))
        .style("added", PartialStyle::new().fg(Color::Green).bg(Color::Red))
        .apply();
    target
}

#[test]
fn spans_take_their_whole_style_and_clip_to_the_line() {
    let mut target = row_target(8);
    let line = SpanLine::from([
        Span::new("added", "+12"),
        Span::new("row", ""),
        Span::new("row", " "),
        Span::new("added", "-3"),
    ]);
    let painted = target
        .render(|r| r.spans(geom::Line::new(1, 0, 5), &line))
        .unwrap();
    assert_eq!(painted, 5, "the last span clips at the end of the line");
    target.assert_matches(buf!("X+12 -XX"));
    let style = |x| target.buf.get(geom::Point { x, y: 0 }).unwrap().style;
    assert_eq!((style(1).fg, style(1).bg), (Color::Green, Color::Red));
    assert_eq!(style(4).bg, Color::Blue, "a span paints its own ground");

    let painted = target
        .render(|r| r.spans(geom::Line::new(0, 0, 8), [Span::new("row", "ab")]))
        .unwrap();
    assert_eq!(painted, 2);
    target.assert_matches(buf!("ab12 -XX"));
}

#[test]
fn spans_over_a_row_keep_its_ground_and_clip_to_the_line() {
    let mut target = row_target(6);
    let line = [
        Span::new("added", "+12"),
        Span::new("row", " "),
        Span::new("added", "-3"),
    ];
    let painted = target
        .render(|r| r.spans_over(geom::Line::new(0, 0, 5), "row", &line))
        .unwrap();
    assert_eq!(painted, 5, "the last span clips at the end of the line");
    target.assert_matches(buf!("+12 -X"));
    let cell = target.buf.get(geom::Point { x: 0, y: 0 }).unwrap();
    assert_eq!(cell.style.fg, Color::Green);
    assert_eq!(cell.style.bg, Color::Blue, "a span keeps the base ground");
}

#[test]
fn spans_paint_nothing_on_a_line_without_width() {
    let mut target = row_target(3);
    let line = SpanLine::from(Span::new("row", "abc"));
    let empty = geom::Line::new(1, 0, 0);
    assert_eq!(target.render(|r| r.spans(empty, &line)).unwrap(), 0);
    assert_eq!(
        target
            .render(|r| r.spans_over(empty, "row", &line))
            .unwrap(),
        0
    );
    target.assert_matches(buf!("XXX"));
}

#[test]
fn cursors_clip_to_the_view_and_a_later_one_replaces_an_earlier_one() {
    use std::time::Instant;

    use crate::{
        core::{
            cursor::{self, CursorRequest},
            id::testing_node_id,
        },
        style::effects,
    };

    let mut target = TestTarget::new(geom::Rect::new(2, 0, 3, 1));
    let node = testing_node_id();
    let mut cursors = Vec::new();
    let dim = [effects::brightness(0.5)];
    {
        let mut render = Render::new(
            &target.stylemap,
            &mut target.style,
            &mut target.buf,
            target.clip,
            geom::Point::ZERO,
        )
        .with_effects(&dim)
        .with_frame(RenderFrame {
            node,
            clocks: MotionClocks::at(Instant::now()),
            cursors: &mut cursors,
        });
        render.cursor(geom::Point { x: 1, y: 0 }, CursorRequest::new(cursor::TEXT));
        render.cursor(geom::Point { x: 2, y: 0 }, CursorRequest::new(cursor::TEXT));
        render.cursor(
            geom::Point { x: 3, y: 0 },
            CursorRequest::new(cursor::VI_NORMAL),
        );
    }
    assert_eq!(
        cursors.len(),
        1,
        "a node holds one cursor, and a clipped one is dropped"
    );
    assert_eq!(cursors[0].node, node);
    assert_eq!(cursors[0].location, geom::Point { x: 1, y: 0 });
    assert_eq!(cursors[0].request.role, cursor::VI_NORMAL);
    assert_eq!(
        cursors[0].effects.len(),
        1,
        "the node's effects apply to its cursor"
    );
}

#[test]
fn moving_styles_record_motion_for_the_cells_they_paint() {
    use std::time::Duration;

    use crate::style::{Animation, Paint};

    let mut target = TestTarget::new(geom::Rect::new(0, 0, 4, 2));
    target
        .stylemap
        .rules()
        .fg(
            "moving",
            Paint::animated(Animation::pulse(
                Color::Red,
                Color::Blue,
                Duration::from_millis(500),
            )),
        )
        .apply();
    target
        .render(|r| r.text("moving", geom::Line::new(0, 0, 2), "ab"))
        .unwrap();
    assert!(target.buf.has_motion());
    target
        .render(|r| r.fill("", geom::Rect::new(0, 0, 4, 2), ' '))
        .unwrap();
    assert!(!target.buf.has_motion(), "the fill owns the cells now");
}

#[test]
fn styled_cells_combine_paints_and_resolve_them_in_place() {
    use crate::style::{GradientSpec, GradientStop, Paint, Style};

    let mut target = TestTarget::new(geom::Rect::new(0, 0, 4, 1));
    let black = Color::Rgb { r: 0, g: 0, b: 0 };
    let white = Color::Rgb {
        r: 255,
        g: 255,
        b: 255,
    };
    let ramp = GradientSpec::with_stops(
        0.0,
        vec![GradientStop::new(0.0, black), GradientStop::new(1.0, white)],
    );
    target
        .stylemap
        .rules()
        .fg("low", Color::Red)
        .fg("ramp", Paint::gradient(ramp.clone()))
        .apply();
    let bar = geom::Rect::new(0, 0, 4, 1);
    target
        .render(|r| {
            let style = Style {
                fg: r.resolve_style("low").fg,
                bg: r.resolve_style("ramp").fg,
                attrs: AttrSet::default(),
            };
            for x in 0..4 {
                r.put_styled(&style, bar, geom::Point { x, y: 0 }, '▌')?;
            }
            // A point outside the clip writes nothing.
            r.put_styled(&style, bar, geom::Point { x: 9, y: 0 }, '▌')
        })
        .unwrap();
    target.assert_matches(buf!("▌▌▌▌"));
    let cell = |x| target.buf.get(geom::Point { x, y: 0 }).unwrap().style;
    assert_eq!(cell(0).fg, Color::Red, "the glyph takes the first paint");
    assert_eq!(
        cell(0).bg,
        ramp.color_at(bar, geom::Point::ZERO),
        "the ground takes the second paint, resolved in place"
    );
    assert_ne!(
        cell(0).bg,
        cell(3).bg,
        "the gradient resolves across the bar"
    );
    assert!(
        !target.buf.has_motion(),
        "solid and still paints do not move"
    );
}

#[test]
fn styled_cells_move_with_their_paints() {
    use std::time::Duration;

    use crate::style::{Animation, Paint, Style};

    let mut target = TestTarget::new(geom::Rect::new(0, 0, 2, 1));
    target
        .stylemap
        .rules()
        .fg(
            "moving",
            Paint::animated(Animation::pulse(
                Color::Red,
                Color::Blue,
                Duration::from_millis(500),
            )),
        )
        .apply();
    let rect = geom::Rect::new(0, 0, 2, 1);
    target
        .render(|r| {
            let style = Style {
                fg: Paint::solid(Color::Black),
                bg: r.resolve_style("moving").fg,
                attrs: AttrSet::default(),
            };
            r.put_styled(&style, rect, geom::Point::ZERO, '▎')
        })
        .unwrap();
    assert!(target.buf.has_motion(), "a moving paint moves its cell");
}

#[test]
fn styled_cells_take_the_effect_stack_once() {
    use crate::style::{Style, effects};

    let mut target = TestTarget::new(geom::Rect::new(0, 0, 1, 1));
    let red = Color::Rgb { r: 200, g: 0, b: 0 };
    target.stylemap.rules().fg("low", red).apply();
    let effects = [effects::brightness(0.5)];
    let mut render = Render::new(
        &target.stylemap,
        &mut target.style,
        &mut target.buf,
        target.clip,
        geom::Point::ZERO,
    )
    .with_effects(&effects);
    let style = Style {
        fg: render.resolve_style("low").fg,
        bg: render.resolve_style("low").fg,
        attrs: AttrSet::default(),
    };
    render
        .put_styled(&style, target.clip, geom::Point::ZERO, '▌')
        .unwrap();
    let cell = target.buf.get(geom::Point::ZERO).unwrap().style;
    assert_eq!(
        cell.fg,
        red.scale_brightness(0.5),
        "the effect applies once"
    );
}

#[test]
fn a_still_styled_cell_replaces_a_moving_one() {
    use std::time::Duration;

    use crate::style::{Animation, Paint, Style};

    let mut target = TestTarget::new(geom::Rect::new(0, 0, 1, 1));
    target
        .stylemap
        .rules()
        .fg(
            "moving",
            Paint::animated(Animation::pulse(
                Color::Red,
                Color::Blue,
                Duration::from_millis(500),
            )),
        )
        .apply();
    let rect = geom::Rect::new(0, 0, 1, 1);
    target
        .render(|r| {
            let moving = Style {
                fg: r.resolve_style("moving").fg,
                bg: Paint::solid(Color::Black),
                attrs: AttrSet::default(),
            };
            r.put_styled(&moving, rect, geom::Point::ZERO, '▌')?;
            let still = Style {
                fg: Paint::solid(Color::Red),
                bg: Paint::solid(Color::Black),
                attrs: AttrSet::default(),
            };
            r.put_styled(&still, rect, geom::Point::ZERO, '▌')
        })
        .unwrap();
    assert!(
        !target.buf.has_motion(),
        "the still cell owns the motion now"
    );
}

#[test]
fn styled_cells_land_where_the_clip_translates_them() {
    use crate::style::{Paint, Style};

    let mut target = TestTarget::new(geom::Rect::new(5, 5, 3, 2));
    let style = Style {
        fg: Paint::solid(Color::Red),
        bg: Paint::solid(Color::Black),
        attrs: AttrSet::default(),
    };
    let rect = geom::Rect::new(5, 5, 3, 2);
    target
        .render(|r| {
            r.put_styled(&style, rect, geom::Point { x: 6, y: 6 }, '▌')?;
            r.put_styled(&style, rect, geom::Point { x: 4, y: 4 }, '▌')
        })
        .unwrap();
    target.assert_matches(buf!("XXX" "X▌X"));
}

#[test]
fn a_scoped_origin_moves_drawing_and_clips_it_to_the_cells_past_the_origin() {
    let mut target = TestTarget::new(geom::Rect::new(0, 0, 6, 3));
    target
        .render(|r| {
            r.with_origin(geom::Point { x: 2, y: 1 }, |r| {
                r.fill("default", geom::Rect::new(0, 0, 2, 1), '#')?;
                // Cells past the parent's clip stay unpainted.
                r.text("default", geom::Line::new(0, 1, 10), "abcdefgh")
            })
        })
        .unwrap();
    target.assert_matches(buf!(
        "XXXXXX"
        "XX##XX"
        "XXabcd"
    ));
}

#[test]
fn a_scoped_origin_before_the_clip_hides_what_lies_before_it() {
    // The clip starts at column 3, so a scope at column 1 sees its own
    // columns from 2 on.
    let mut target = TestTarget::new(geom::Rect::new(3, 0, 4, 1));
    target
        .render(|r| {
            r.with_origin(geom::Point { x: 1, y: 0 }, |r| {
                r.text("default", geom::Line::new(0, 0, 6), "012345")
            })
        })
        .unwrap();
    target.assert_matches(buf!("2345"));
}

#[test]
fn a_scoped_effect_applies_inside_its_scope_alone() {
    use crate::style::effects;

    let mut target = TestTarget::new(geom::Rect::new(0, 0, 2, 1));
    target
        .stylemap
        .rules()
        .style(
            "row",
            PartialStyle::new().fg(Color::Rgb {
                r: 200,
                g: 200,
                b: 200,
            }),
        )
        .apply();
    target
        .render(|r| {
            r.with_effect(effects::brightness(0.5), |r| {
                r.text("row", geom::Line::new(0, 0, 1), "a")
            })?;
            r.text("row", geom::Line::new(1, 0, 1), "b")
        })
        .unwrap();
    let inside = target.buf.get(geom::Point { x: 0, y: 0 }).unwrap();
    let outside = target.buf.get(geom::Point { x: 1, y: 0 }).unwrap();
    assert_eq!(
        outside.style.fg,
        Color::Rgb {
            r: 200,
            g: 200,
            b: 200
        }
    );
    assert_ne!(
        inside.style.fg, outside.style.fg,
        "the effect dims the scope"
    );
}

struct RecordedIconRequest {
    name: String,
    cols: u8,
    stroke_tenths: u8,
}

struct FakeIconProvider {
    id: GraphicId,
    last_request: Option<RecordedIconRequest>,
}

impl FakeIconProvider {
    fn new(id: GraphicId) -> Self {
        Self {
            id,
            last_request: None,
        }
    }
}

impl IconProvider for FakeIconProvider {
    fn resolve(&mut self, request: IconRequest<'_>) -> Option<IconRaster> {
        use std::sync::Arc;

        self.last_request = Some(RecordedIconRequest {
            name: request.name.to_owned(),
            cols: request.cols,
            stroke_tenths: request.stroke_tenths,
        });
        if request.name == "missing" {
            return None;
        }
        Some(IconRaster {
            id: self.id,
            revision: 1,
            width: 4,
            height: 4,
            rgba: Arc::new(vec![255; 4 * 4 * 4]),
        })
    }
}

#[test]
fn icons_paint_placeholders_preserve_screen_text_and_respect_enabled_flag() {
    use crate::icon::{Icon, IconStyle};

    let id = GraphicId::new(0x12_34_56).unwrap();
    let mut provider = FakeIconProvider::new(id);
    let mut target = row_target(10);
    let line = SpanLine::from([
        Span::icon("added", Icon::new("play"), "▶"),
        Span::new("row", "00:05"),
    ]);

    {
        let mut r = Render::new(
            &target.stylemap,
            &mut target.style,
            &mut target.buf,
            target.clip,
            geom::Point::ZERO,
        )
        .with_graphics(GraphicsCapabilities {
            kitty_placeholders: true,
            cell_pixels: Some((18, 36)),
        })
        .with_icons(
            IconStyle::new().with_stroke_tenths(25),
            true,
            Some(&mut provider),
        );
        let painted = r
            .spans_over(geom::Line::new(0, 0, 10), "row", &line)
            .unwrap();
        assert_eq!(painted, 7);
    }

    let last = provider
        .last_request
        .as_ref()
        .expect("provider should be queried");
    assert_eq!(last.name, "play");
    assert_eq!(last.cols, 2);
    assert_eq!(last.stroke_tenths, 25);

    // Cells carry U+10EEEE placeholders with 24-bit GraphicId foreground and
    // row bg.
    let c0 = target.buf.get(geom::Point { x: 0, y: 0 }).unwrap();
    let c1 = target.buf.get(geom::Point { x: 1, y: 0 }).unwrap();
    assert_eq!(c0.ch, PLACEHOLDER_CHAR);
    assert_eq!(c1.ch, PLACEHOLDER_CHAR);
    assert_eq!(c0.style.fg, id.rgb());
    assert_eq!(c1.style.fg, id.rgb());
    assert_eq!(c0.style.bg, Color::Blue);
    assert_eq!(c1.style.bg, Color::Blue);
    assert_eq!(target.buf.graphics().len(), 1);
    assert_eq!(target.buf.graphics()[0].id, id);

    // screen_text() and find_text() still expose fallback text for automation.
    assert!(target.buf.screen_text().starts_with("▶ 00:05"));
    assert_eq!(
        target.buf.find_text("▶", geom::Rect::new(0, 0, 10, 1)),
        Some(geom::Rect::new(0, 0, 1, 1))
    );
    assert_eq!(
        target
            .buf
            .find_text("▶ 00:05", geom::Rect::new(0, 0, 10, 1)),
        Some(geom::Rect::new(0, 0, 7, 1))
    );

    // Disabling icons renders plain fallback text without graphics.
    let mut disabled_target = row_target(10);
    {
        let mut r = Render::new(
            &disabled_target.stylemap,
            &mut disabled_target.style,
            &mut disabled_target.buf,
            disabled_target.clip,
            geom::Point::ZERO,
        )
        .with_graphics(GraphicsCapabilities {
            kitty_placeholders: true,
            cell_pixels: Some((18, 36)),
        })
        .with_icons(IconStyle::default(), false, Some(&mut provider));
        r.spans_over(geom::Line::new(0, 0, 10), "row", &line)
            .unwrap();
    }
    assert!(disabled_target.buf.graphics().is_empty());
    assert_eq!(
        disabled_target
            .buf
            .get(geom::Point { x: 0, y: 0 })
            .unwrap()
            .ch,
        '▶'
    );
}

#[test]
fn icon_in_spans_over_preserves_row_gradient_and_short_line_omits_half_icon() {
    use crate::{
        icon::{Icon, IconStyle},
        style::{GradientSpec, GradientStop, Paint},
    };

    let id = GraphicId::new(0x01_02_03).unwrap();
    let mut provider = FakeIconProvider::new(id);
    let mut target = TestTarget::new(geom::Rect::new(0, 0, 10, 1));
    let grad = Paint::gradient(GradientSpec::with_stops(
        0.0,
        vec![
            GradientStop::new(0.0, Color::Rgb { r: 0, g: 0, b: 0 }),
            GradientStop::new(
                1.0,
                Color::Rgb {
                    r: 200,
                    g: 200,
                    b: 200,
                },
            ),
        ],
    ));
    target
        .stylemap
        .rules()
        .style("row", PartialStyle::new().bg(grad))
        .style(
            "icon",
            PartialStyle::new().fg(Color::Rgb {
                r: 255,
                g: 255,
                b: 255,
            }),
        )
        .apply();

    let spans = SpanLine::from([
        Span::new("icon", "ab"),
        Span::icon("icon", Icon::new("play"), "▶"),
        Span::new("icon", "cd"),
    ]);
    {
        let mut r = Render::new(
            &target.stylemap,
            &mut target.style,
            &mut target.buf,
            target.clip,
            geom::Point::ZERO,
        )
        .with_graphics(GraphicsCapabilities {
            kitty_placeholders: true,
            cell_pixels: Some((18, 36)),
        })
        .with_icons(IconStyle::default(), true, Some(&mut provider));
        r.spans_over(geom::Line::new(0, 0, 10), "row", &spans)
            .unwrap();
    }
    // Background gradient increases strictly across cells 1 -> 2 -> 3 -> 4 (no
    // restart at icon).
    let bgs: Vec<_> = (0..6)
        .map(|x| {
            target
                .buf
                .get(geom::Point { x, y: 0 })
                .unwrap()
                .style
                .bg
                .rgb()
                .0
        })
        .collect();
    assert!(
        bgs[1] < bgs[2] && bgs[2] < bgs[3] && bgs[3] < bgs[4],
        "bgs = {bgs:?}"
    );

    // When only 1 column remains for a 2-col icon, paint a blank instead of
    // half an icon.
    let mut narrow = row_target(3);
    let narrow_spans = SpanLine::from([
        Span::new("added", "ab"),
        Span::icon("added", Icon::new("play"), "▶"),
    ]);
    {
        let mut r = Render::new(
            &narrow.stylemap,
            &mut narrow.style,
            &mut narrow.buf,
            narrow.clip,
            geom::Point::ZERO,
        )
        .with_graphics(GraphicsCapabilities {
            kitty_placeholders: true,
            cell_pixels: Some((18, 36)),
        })
        .with_icons(IconStyle::default(), true, Some(&mut provider));
        r.spans_over(geom::Line::new(0, 0, 3), "row", &narrow_spans)
            .unwrap();
    }
    assert!(narrow.buf.graphics().is_empty());
    assert_eq!(narrow.buf.get(geom::Point { x: 2, y: 0 }).unwrap().ch, ' ');
}

#[test]
fn transition_and_cursor_never_corrupt_icon_placeholder_foreground() {
    use std::time::{Duration, Instant};

    use crate::{
        core::cursor::CursorShape,
        icon::{Icon, IconStyle},
        style::{MotionClocks, effects},
    };

    let id = GraphicId::new(0x0A_0B_0C).unwrap();
    let mut provider = FakeIconProvider::new(id);
    let mut target = row_target(6);
    let start = Instant::now();
    {
        let mut r = Render::new(
            &target.stylemap,
            &mut target.style,
            &mut target.buf,
            target.clip,
            geom::Point::ZERO,
        )
        .with_graphics(GraphicsCapabilities {
            kitty_placeholders: true,
            cell_pixels: Some((18, 36)),
        })
        .with_icons(IconStyle::default(), true, Some(&mut provider));
        let fade = effects::transition(effects::brightness(0.5), Duration::from_millis(120));
        r.with_effect(fade, |r| {
            r.icon("added", geom::Point { x: 0, y: 0 }, &Icon::new("play"), "▶")
        })
        .unwrap();
    }

    assert!(
        target.buf.has_motion(),
        "transition records bg motion on icon"
    );
    let mid = MotionClocks {
        now: start + Duration::from_millis(60),
        ..MotionClocks::at(start)
    };
    target.buf.apply_motion(&mid);
    let cell = target.buf.get(geom::Point { x: 0, y: 0 }).unwrap();
    assert_eq!(cell.ch, PLACEHOLDER_CHAR);
    assert_eq!(
        cell.style.fg,
        id.rgb(),
        "motion must preserve the 24-bit Kitty image ID in fg"
    );

    // Painting a block cursor on top of a placeholder cell also preserves fg.
    let paint = target
        .buf
        .paint_cursor(geom::Point { x: 0, y: 0 }, CursorShape::Block, Color::White)
        .unwrap();
    assert_eq!(paint.on.fg, id.rgb());
    assert_eq!(paint.on.bg, Color::White);
}
