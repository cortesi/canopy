//! A framed panel centred over the view.

use std::result;

use canopy::{
    Child, Context, EventOutcome, NodeId, TypedId, ViewContext, Widget,
    error::Result,
    input::Event,
    layout::{Direction, Edges, Layout, LayoutOverride, Sizing},
    render::Render,
};

use crate::{CaptionPlacement, Frame, FrameError, FrameSpec};

canopy::slot!(FrameSlot: Frame);

/// Rows and columns left around the frame by default, so the view shows
/// through.
const MARGIN: u32 = 1;

/// A titled frame that fits its body, centred over whatever the dialog
/// covers.
///
/// The dialog keeps a margin clear around its frame and swallows clicks on
/// it, so a click beside the frame never reaches the view behind. It pushes
/// the `dialog` layer, so one set of `dialog/<part>` rules styles every
/// dialog's frame, ground, and buttons. A host builds one with
/// `Dialog::new().with_title(..)` and mounts it with its body through
/// [`Dialog::add`].
pub struct Dialog {
    /// Before mounting, this becomes the dialog's frame slot.
    frame: Option<Box<Frame>>,
    /// Title drawn on the frame.
    title: Option<String>,
    /// Widest the frame gets, when capped.
    max_width: Option<u32>,
    /// Space kept clear around the frame.
    margin: Edges,
}

impl Default for Dialog {
    fn default() -> Self {
        Self::new()
    }
}

impl Dialog {
    /// Construct an untitled dialog with a one-cell margin.
    pub fn new() -> Self {
        Self {
            frame: None,
            title: None,
            max_width: None,
            margin: Edges::all(MARGIN),
        }
    }

    /// Use this specification in both focus states.
    pub fn with_frame_spec(mut self, spec: FrameSpec) -> result::Result<Self, FrameError> {
        self.frame = Some(Box::new(Frame::from_spec(spec)?));
        Ok(self)
    }

    /// Give the focused frame a look with the same geometry and captions.
    pub fn with_focus_spec(mut self, spec: FrameSpec) -> result::Result<Self, FrameError> {
        let frame = self.frame.take().unwrap_or_default();
        self.frame = Some(Box::new(frame.with_focus_spec(spec)?));
        Ok(self)
    }

    /// Put the title in the top rule or in a row of its own.
    #[must_use]
    pub fn with_caption_placement(mut self, placement: CaptionPlacement) -> Self {
        let frame = self.frame.take().unwrap_or_default();
        self.frame = Some(Box::new(frame.with_caption_placement(placement)));
        self
    }

    /// Title the frame.
    #[must_use]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Cap the frame's width, borders included.
    #[must_use]
    pub fn with_max_width(mut self, width: u32) -> Self {
        self.max_width = Some(width);
        self
    }

    /// Replace the space kept clear around the frame.
    #[must_use]
    pub fn with_margin(mut self, margin: Edges) -> Self {
        self.margin = margin;
        self
    }

    /// Add this dialog under `parent`, framing `body`, and return both.
    ///
    /// `body` is a widget, or a [`Child`] with a name or a layer. A layer
    /// covers the body and not the frame, which takes the `dialog` rules.
    ///
    /// The frame measures its body, so the dialog is only as large as what it
    /// shows; the margin caps a large body, which then scrolls.
    pub fn add<W: Widget + 'static>(
        mut self,
        ctx: &mut dyn Context,
        parent: impl Into<NodeId>,
        body: impl Into<Child<W>>,
    ) -> Result<(TypedId<Self>, TypedId<W>)> {
        let mut frame = *self.frame.take().unwrap_or_default();
        if let Some(title) = self.title.take() {
            frame.set_title(title);
        }
        let mut size = LayoutOverride::new()
            .width(Sizing::Measure)
            .height(Sizing::Measure);
        if let Some(width) = self.max_width {
            size = size.max_width(width);
        }
        let dialog = ctx.add_child(parent, self)?;
        let frame = ctx.add_slot::<FrameSlot>(dialog, frame)?;
        ctx.set_layout_override(frame, size)?;
        let body = ctx.add_child(frame, body)?;
        Ok((dialog, body))
    }

    /// Return the frame of the dialog at `dialog`.
    pub fn frame(ctx: &dyn Context, dialog: impl Into<NodeId>) -> Result<TypedId<Frame>> {
        ctx.get_slot::<FrameSlot>(dialog)
    }

    /// Show `title` on the frame of the dialog at `dialog`.
    pub fn set_title(
        ctx: &mut dyn Context,
        dialog: impl Into<NodeId>,
        title: impl Into<String>,
    ) -> Result<()> {
        let frame = Self::frame(ctx, dialog)?;
        ctx.update(frame, |frame: &mut Frame| frame.set_title(title))
    }
}

impl Widget for Dialog {
    fn layout(&self) -> Layout {
        // A stack centres the frame over what the dialog covers, and the
        // margin keeps that visible around it.
        Layout::fill()
            .direction(Direction::Stack)
            .align_center()
            .padding(self.margin)
    }

    fn render(&mut self, render: &mut Render, _ctx: &dyn ViewContext) -> Result<()> {
        render.push_layer("dialog");
        Ok(())
    }

    fn on_event(&mut self, event: &Event, _ctx: &mut dyn Context) -> Result<EventOutcome> {
        // A click on the margin or the frame belongs to the dialog, not to
        // what it covers.
        match event {
            Event::Mouse(_) => Ok(EventOutcome::Handle),
            _ => Ok(EventOutcome::Ignore),
        }
    }
}

#[cfg(test)]
mod tests {
    use canopy::{layout::FrameMode, style::Color, testing::harness::Harness};

    use super::*;
    use crate::{Container, Text};

    /// Show a dialog around `body`, whose node is at `path`, and return the
    /// colors of the body and of the frame.
    fn shown(body: Child<Text>, path: &str) -> Result<[Color; 2]> {
        let mut harness = Harness::builder(Container::stack())
            .size(16, 5)
            .configure(|setup| {
                setup.widget_styles(|_, rules| {
                    rules
                        .fg("text", Color::Green)
                        .fg("panel/text", Color::Red)
                        .fg("frame", Color::Green)
                        .fg("panel/frame", Color::Red)
                        .apply();
                });
                Ok(())
            })
            .frame_mode(FrameMode::Glyphs)
            .build()?;
        let body = harness.canopy.with_root_context(|ctx| {
            let root = ctx.node_id();
            let (_, body) = Dialog::new().add(ctx, root, body)?;
            Ok(body)
        })?;
        assert_eq!(harness.find_nodes(path)?, [body.into()]);
        harness.render()?;
        let color = |text| harness.tbuf().style_of(text).expect("the text shows").fg;
        Ok([color("body"), color("╭")])
    }

    #[test]
    fn the_body_takes_the_name_and_the_layer_that_the_host_gives() -> Result<()> {
        let body = Text::new("body").named("side").with_layer("panel");
        assert_eq!(
            shown(body, "container/dialog/frame/side")?,
            [Color::Red, Color::Green],
            "the layer covers the body and not the frame"
        );
        assert_eq!(
            shown(Text::new("body").into(), "container/dialog/frame/text")?,
            [Color::Green, Color::Green]
        );
        Ok(())
    }
}
