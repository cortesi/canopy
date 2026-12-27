mod logs;
mod readout;

use canopy::{
    Context, NodeId, Register, Setup, TypedId, ViewContext, Widget, derive_commands, error::Result,
    geom::Point, layout::Layout, render::Render,
};
use logs::Logs;
use readout::Readout;

use crate::frame;

/// Default inspector bindings exposed through `inspector.default_bindings()`.
const DEFAULT_BINDINGS: &str = r#"
canopy.keymap({
    path = "inspector",
    { key = "i", description = "Cycle frame details", action = command.inspector.details() },
    { key = "t", description = "Trace this cell", action = command.inspector.step(0, 0) },
    { key = "Left", description = "Trace previous column", action = command.inspector.step(-1, 0) },
    { key = "Right", description = "Trace next column", action = command.inspector.step(1, 0) },
    { key = "shift-Up", description = "Trace previous row", action = command.inspector.step(0, -1) },
    { key = "shift-Down", description = "Trace next row", action = command.inspector.step(0, 1) },
})
canopy.keymap({
    path = "logs",
    { key = "C", description = "Clear the log", action = command.logs.clear() },
    {
        key = "d",
        description = "Delete selected log entry",
        action = command.logs.delete_selected(),
    },
    { key = { "j", "Down" }, description = "Next log entry", action = command.logs.select_by(1) },
    {
        key = { "k", "Up" },
        description = "Previous log entry",
        action = command.logs.select_by(-1),
    },
    { key = "g", description = "First log entry", action = command.logs.select_first() },
    { key = "G", description = "Last log entry", action = command.logs.select_last() },
    { key = { "Space", "PageDown" }, description = "Page down", action = "canopy.nav.page_down" },
    { key = "PageUp", description = "Page up", action = "canopy.nav.page_up" },
})
"#;

/// Inspector overlay widget.
///
/// Keeps the latest 1,000 log entries, truncating each to 4,096 UTF-8 bytes.
pub struct Inspector {
    /// The frozen trace above the live log.
    readout: TypedId<Readout>,
}

#[derive_commands]
impl Inspector {
    /// Capture a physical cell on the next successful paint.
    #[command]
    pub fn inspect(&self, ctx: &mut dyn Context, x: u32, y: u32) -> Result<()> {
        ctx.with_widget_mut(self.readout, |panel: &mut Readout, ctx| {
            panel.trace(ctx, Point::new(x, y))
        })
    }

    /// Move the physical cell selection, stopping at the screen edges.
    #[command]
    pub fn step(&self, ctx: &mut dyn Context, dx: i32, dy: i32) -> Result<()> {
        ctx.with_widget_mut(self.readout, |panel: &mut Readout, ctx| {
            panel.step(ctx, dx, dy)
        })
    }

    /// Switch between the compact readout, probe details and logs.
    #[command]
    pub fn details(&self, ctx: &mut dyn Context) -> Result<()> {
        ctx.update(self.readout, |panel: &mut Readout| panel.cycle())
    }

    /// Build the inspector subtree and return its node id.
    pub(crate) fn install(context: &mut dyn Context) -> Result<NodeId> {
        let logs_id = context.create_detached(Logs::new())?;
        let frame_id = context.create_detached(frame::Frame::new())?;
        let readout = context.create_detached(Readout::default())?;
        context.set_children(frame_id, vec![readout.into(), logs_id.into()])?;

        let inspector_id = context.create_detached(Self { readout })?;
        context.set_children(inspector_id, vec![frame_id.into()])?;

        Ok(inspector_id.into())
    }
}

impl Widget for Inspector {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn render(&mut self, r: &mut Render, _ctx: &dyn ViewContext) -> Result<()> {
        r.push_layer("inspector");
        Ok(())
    }
}

impl Register for Inspector {
    fn register(setup: &mut Setup) -> Result<()> {
        setup.add_commands::<Self>()?;
        setup.register_default_bindings("inspector", DEFAULT_BINDINGS)?;
        Logs::register(setup)?;
        Ok(())
    }
}
