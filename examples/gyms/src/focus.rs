use canopy::{
    CanopyBuilder, Context, Register, Setup, ViewContext, Widget, derive_commands,
    error::Result,
    geom::Size,
    layout::{Direction, Layout, LayoutOverride, Sizing},
    render::Render,
    tree::{FocusDirection, FocusScope},
};
use canopy_widgets::Root;

/// Default bindings for the focus gym demo.
const DEFAULT_BINDINGS: &str = r#"
root.default_bindings()

canopy.bind({ key = "p", description = "Log demo message", action = function()
    canopy.log("focus gym")
end })
canopy.keymap({
    path = "focus_gym",
    { key = "Tab", description = "Next focus", action = command.root.focus("next") },
    {
        mouse = "ScrollDown",
        description = "Next focus",
        action = function()
            root.focus("next")
        end,
    },
    {
        mouse = "ScrollUp",
        description = "Previous focus",
        action = function()
            root.focus("prev")
        end,
    },
    { key = { "Right", "l" }, description = "Focus right", action = command.root.focus("right") },
    { key = { "Left", "h" }, description = "Focus left", action = command.root.focus("left") },
    { key = { "Up", "k" }, description = "Focus up", action = command.root.focus("up") },
    { key = { "Down", "j" }, description = "Focus down", action = command.root.focus("down") },
    {
        key = "x",
        description = "Delete focused block",
        action = command.focus_gym.delete_focused(),
    },
})
canopy.keymap({
    path = "block",
    phase = "before_widget",
    { key = "s", description = "Split block", action = command.block.split() },
    { key = "a", description = "Add block", action = command.block.add() },
    { key = "[", description = "Decrease grow", action = command.block.flex_grow_dec() },
    { key = "]", description = "Increase grow", action = command.block.flex_grow_inc() },
})
canopy.keymap({
    path = "block",
    {
        mouse = "LeftDown",
        description = "Focus block",
        action = function()
            block.focus()
        end,
    },
    {
        mouse = "MiddleDown",
        description = "Split block",
        action = function()
            block.split()
        end,
    },
    {
        mouse = "RightDown",
        description = "Add block",
        action = function()
            block.add()
        end,
    },
})
"#;

/// A focusable block that can split into children.
pub struct Block {
    /// True for horizontal layout.
    horizontal: bool,
}

#[derive_commands]
impl Block {
    /// Construct a block with the requested orientation.
    fn new(horizontal: bool) -> Self {
        Self { horizontal }
    }

    /// Return true when the available area is too small to split.
    fn size_limited(&self, a: Size) -> bool {
        (self.horizontal && a.w <= 4) || (!self.horizontal && a.h <= 4)
    }

    /// Adjust flex factors by the requested deltas and apply the updated
    /// layout.
    fn adjust_flex(&self, c: &mut dyn Context, delta: i32) -> Result<()> {
        if let Some(view) = c.view_of(c.node_id())
            && (view.outer.w <= 1 || view.outer.h <= 1)
            && delta < 0
        {
            return Ok(());
        }

        let parent_dir = c
            .parent_of(c.node_id())
            .and_then(|parent| (c as &dyn ViewContext).layout_of(parent))
            .map(|layout| layout.direction);

        let adjust_horizontal = match parent_dir {
            Some(Direction::Row) => true,
            Some(Direction::Column) => false,
            Some(Direction::Stack) | None => self.horizontal,
        };

        let Layout {
            mut width,
            mut height,
            ..
        } = c.layout_of(c.node_id()).unwrap_or_default();
        let sizing = if adjust_horizontal {
            &mut width
        } else {
            &mut height
        };
        let weight = match *sizing {
            Sizing::Flex(w) => w,
            _ => 1,
        };
        *sizing = Sizing::Flex(weight.saturating_add_signed(delta).max(1));
        c.set_layout_override(
            c.node_id(),
            LayoutOverride::new().width(width).height(height),
        )
    }

    #[command]
    /// Add a block if space permits: after this one, or as the last one in it
    /// when it is split. The root block takes no block beside it.
    fn add(&self, c: &mut dyn Context) -> Result<()> {
        let node = c.node_id();
        if let Some(first_child) = c.children_of(node).first().copied() {
            if let Some(view) = c.view_of(first_child)
                && !self.size_limited(view.outer.size())
            {
                c.add_child(node, Self::new(!self.horizontal))?;
            }
            return Ok(());
        }
        let Some(parent) = c
            .parent_of(node)
            .filter(|parent| c.typed_id::<Self>(*parent).is_ok())
        else {
            return Ok(());
        };
        // The parent lays its blocks out along the other axis, and its limit
        // counts.
        if Self::new(!self.horizontal).size_limited(c.view().outer.size()) {
            return Ok(());
        }
        let mut blocks = c.children_of(parent);
        let after = blocks
            .iter()
            .position(|block| *block == node)
            .map_or(blocks.len(), |index| index + 1);
        blocks.insert(after, c.create_detached(Self::new(self.horizontal))?.into());
        c.set_children(parent, blocks)
    }

    #[command]
    /// Split into two child blocks.
    fn split(&self, c: &mut dyn Context) -> Result<()> {
        let view = c.view();
        let size = view.outer.size();
        if !self.size_limited(size) && c.children_of(c.node_id()).is_empty() {
            c.add_child(c.node_id(), Self::new(!self.horizontal))?;
            c.add_child(c.node_id(), Self::new(!self.horizontal))?;
            c.focus_move(FocusScope::Current, FocusDirection::Next)?;
        }
        Ok(())
    }

    #[command]
    /// Increase this block's flex grow coefficient.
    fn flex_grow_inc(&self, c: &mut dyn Context) -> Result<()> {
        self.adjust_flex(c, 1)
    }

    #[command]
    /// Decrease this block's flex grow coefficient.
    fn flex_grow_dec(&self, c: &mut dyn Context) -> Result<()> {
        self.adjust_flex(c, -1)
    }

    #[command]
    /// Focus this block.
    fn focus(&self, c: &mut dyn Context) -> Result<()> {
        c.set_focus(c.node_id())?;
        Ok(())
    }
}

impl Widget for Block {
    fn accept_focus(&self, ctx: &dyn ViewContext) -> bool {
        ctx.children_of(ctx.node_id()).is_empty()
    }

    fn render(&mut self, r: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
        // Only render leaf blocks (those without children)
        if ctx.children_of(ctx.node_id()).is_empty() {
            let bc = if ctx.is_focused() { "violet" } else { "blue" };
            let rect = ctx.view().outer_rect_local();
            if rect.is_empty() {
                return Ok(());
            }
            r.fill(bc, rect, '\u{2588}')?;
        }
        Ok(())
    }

    fn layout(&self) -> Layout {
        let base = if self.horizontal {
            Layout::row()
        } else {
            Layout::column()
        };
        base.flex_horizontal(1)
            .flex_vertical(1)
            .min_width(1)
            .min_height(1)
            .gap(1)
    }
}

/// Root node for the focus gym demo.
#[derive(Default)]
pub struct FocusGym;

#[derive_commands]
impl FocusGym {
    /// Construct a new focus gym.
    pub fn new() -> Self {
        Self
    }

    #[command]
    /// Delete the currently focused block.
    fn delete_focused(&self, c: &mut dyn Context) -> Result<()> {
        let Some(root_block) = c
            .children_of(c.node_id())
            .into_iter()
            .find(|node| c.typed_id::<Block>(*node).is_ok())
        else {
            return Ok(());
        };
        let Some(focused) = c.focused_within(root_block) else {
            return Ok(());
        };
        if focused == root_block {
            return Ok(());
        }
        c.remove_subtree(focused)?;
        c.focus_first(FocusScope::Node(root_block))?;
        Ok(())
    }
}

impl Widget for FocusGym {
    fn on_mount(&mut self, c: &mut dyn Context) -> Result<()> {
        c.set_layout_override(c.node_id(), LayoutOverride::fill())?;
        let root_block = c.add_child(c.node_id(), Block::new(true))?;
        c.add_child(root_block, Block::new(false))?;
        c.add_child(root_block, Block::new(false))?;
        Ok(())
    }
}

impl Register for FocusGym {
    fn register(setup: &mut Setup) -> Result<()> {
        Root::register(setup)?;
        setup.add_commands::<Self>()?;
        setup.add_commands::<Block>()?;
        Ok(())
    }
}

/// Queue this demo's bindings and native configuration in their builder phases.
#[must_use]
pub fn binding_setup(builder: CanopyBuilder) -> CanopyBuilder {
    builder.script("focus", DEFAULT_BINDINGS)
}
