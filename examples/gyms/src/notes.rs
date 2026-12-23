//! Short Markdown texts at their natural height, in a page that scrolls.

use canopy::{
    CanopyBuilder, Context, NodeId, Register, Setup, TypedId, Widget, derive_commands,
    error::Result,
    layout::{Layout, LayoutOverride, Sizing},
};
use canopy_markdown::MarkdownText;
use canopy_widgets::{Container, Frame, Scroll};

/// The notes that the first text steps through, each of another height.
const RELEASES: [&str; 3] = [
    "**2.1** fixes the paste of long lines.",
    "# 2.0\n\nThe reader edits a block *in place*.\n\n- `e` opens the block\n- `Esc` keeps the change\n\n\
     > [!warning] Changed\n> The old `edit` command is gone. See [the guide](https://example.com).",
    "**1.9** adds two themes.\n\n| Theme | Ground |\n| - | - |\n| Harbor | dark |\n| Paper | light |",
];

/// The text under the first one, which moves as the first one changes.
const KEYS: &str = "Press **n** for the next note. The frames take the height of their texts, and the \
                    page scrolls when they do not fit.\n\n```luau\nlocal note = canopy.find_node(\"**/markdown_text\")\n```";

/// The gym's own binding, for the next note. `TEXT_SCROLL_BINDINGS` holds the
/// keys that scroll the page.
const BINDINGS: &str = r#"
canopy.keymap({
    path = "notes_gym",
    { key = "n", description = "Next note", action = command.notes_gym.next_note() },
})
"#;

/// Two framed texts, one of which changes.
pub struct NotesGym {
    /// The note of [`RELEASES`] that shows.
    release: usize,
    /// The text that shows it, once mounted.
    note: Option<TypedId<MarkdownText>>,
}

impl Default for NotesGym {
    fn default() -> Self {
        Self::new()
    }
}

#[derive_commands]
impl NotesGym {
    /// Construct the gym at its first note.
    pub fn new() -> Self {
        Self {
            release: 0,
            note: None,
        }
    }

    #[command]
    /// Show the next note, or the first after the last.
    pub fn next_note(&mut self, ctx: &mut dyn Context) -> Result<()> {
        self.release = (self.release + 1) % RELEASES.len();
        let Some(note) = self.note else {
            return Ok(());
        };
        ctx.with_widget_mut(note, |note: &mut MarkdownText, _| {
            note.set_text(RELEASES[self.release]);
            Ok(())
        })
    }
}

impl Widget for NotesGym {
    fn layout(&self) -> Layout {
        Layout::fill()
    }

    fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
        let scroll = ctx.add_child(ctx.node_id(), Scroll::vertical())?;
        // The page takes focus, which puts its scroll on the focus route of
        // the navigation keys.
        let page = Container::new(Layout::column().flex_horizontal(1).gap(1)).with_focusable(true);
        let page = ctx.add_child(scroll, page)?;
        self.note = Some(framed(ctx, page.into(), "Release", RELEASES[self.release])?);
        framed(ctx, page.into(), "Keys", KEYS)?;
        ctx.set_focus(page)?;
        Ok(())
    }
}

/// Add `text` under `parent` in a frame of the text's height, and return it.
fn framed(
    ctx: &mut dyn Context,
    parent: NodeId,
    title: &str,
    text: &str,
) -> Result<TypedId<MarkdownText>> {
    let frame = ctx.add_child(parent, Frame::new().with_title(title))?;
    let size = LayoutOverride::new()
        .flex_horizontal(1)
        .height(Sizing::Measure);
    ctx.set_layout_override(frame, size)?;
    ctx.add_child(frame, MarkdownText::new(text))
}

impl Register for NotesGym {
    fn register(setup: &mut Setup) -> Result<()> {
        MarkdownText::register(setup)?;
        setup.add_commands::<Self>()
    }
}

/// Queue this demo's bindings and native configuration in their builder phases.
#[must_use]
pub fn binding_setup(builder: CanopyBuilder) -> CanopyBuilder {
    builder
        .script("notes-scroll", crate::TEXT_SCROLL_BINDINGS)
        .script("notes", BINDINGS)
}
