#![expect(
    clippy::multiple_inherent_impl,
    reason = "Editor methods are split by rendering, vi, and prompt concerns."
)]
//! Editor widget and supporting types.
//!
//! Editing policy, such as vi modes, search, and selection behavior, belongs on
//! the editor. Buffer mechanics, such as positions, ranges, and edits, belong
//! on the shared text buffer.

/// Layout and wrapping cache.
pub(crate) mod layout;
/// Search state and match helpers.
mod search;
/// Vi mode state helpers.
mod vi;
/// Editor widget implementation.
pub(crate) mod widget;

use canopy::ScriptEnum;
pub use vi::{ViMode, VisualMode};
pub use widget::{MARK_STYLE, PreparedEditorView};

pub use crate::text_buffer::{
    Selection, TextPosition, TextRange, lines, offset_of_position, position_of_offset,
};

#[cfg(test)]
mod tests;

/// Wrapping behavior for the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrapMode {
    /// No wrapping; horizontal scrolling is enabled.
    None,
    /// Soft wrapping at the view width. Rows break between words, and a
    /// word wider than a row breaks between graphemes. Blanks at a break stay
    /// at the end of the upper row. An editor that accepts focus keeps the
    /// last column of the view for the caret.
    Soft,
    /// Soft wrapping as [`WrapMode::Soft`] wraps, but rows break only after
    /// blanks, as prose readers break them: a hyphen or a slash keeps its
    /// word whole.
    Spaces,
}

impl WrapMode {
    /// Return whether rows break at the view width.
    pub fn wraps(self) -> bool {
        self != Self::None
    }
}

/// How an editor takes input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Interaction {
    /// Focusable and editable.
    #[default]
    Edit,
    /// Focusable and navigable, but read-only.
    View,
    /// Read-only and unfocusable: text embedded for display alone, which
    /// focus traversal skips. Such an editor leaves the pointer to its parent,
    /// so a click neither focuses it nor selects.
    Display,
}

impl Interaction {
    /// Return whether edits are refused.
    pub fn read_only(self) -> bool {
        !matches!(self, Self::Edit)
    }

    /// Return whether the editor accepts focus.
    pub fn focusable(self) -> bool {
        !matches!(self, Self::Display)
    }
}

/// Editing mode for the editor widget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditMode {
    /// Text entry mode with direct insertion.
    Text,
    /// Vi-style modal editing. Visual mode follows Neovim with its default
    /// options, and selects as Vim does with 'selection' set to inclusive.
    /// [`Editor::selection`] gives the selected range.
    Vi,
}

/// Line number rendering mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ScriptEnum)]
pub enum LineNumbers {
    /// Do not render line numbers.
    #[default]
    None,
    /// Render absolute line numbers.
    Absolute,
}

/// Configuration for the editor widget.
#[derive(Debug, Clone)]
pub struct EditorConfig {
    /// Allow multi-line content.
    pub multiline: bool,
    /// Whether Enter adds a line to multi-line content. Without it, Enter
    /// reaches the application's bindings, so a host can take Enter for its
    /// own action and add lines with another key through [`Editor::insert`].
    /// A Ctrl or Alt chord of Enter never adds a line.
    pub enter_newline: bool,
    /// Whether Up and Down reach the application's bindings where they
    /// step through a history of the host instead of moving the cursor. In
    /// text mode, Up on the top row and Down on the bottom row reach the
    /// bindings. In vi normal mode, Up and Down reach them unless a prefix
    /// waits for its key, and j and k still move the cursor. Vi insert and
    /// visual modes keep the arrows.
    pub history_arrows: bool,
    /// Wrapping mode.
    pub wrap: WrapMode,
    /// Auto-grow height to fit contents.
    pub auto_grow: bool,
    /// Minimum height when auto-growing.
    pub min_height: u32,
    /// Maximum height when auto-growing.
    pub max_height: Option<u32>,
    /// Edit mode behavior.
    pub mode: EditMode,
    /// Whether the editor edits, views, or only displays its text.
    pub interaction: Interaction,
    /// Line number rendering mode.
    pub line_numbers: LineNumbers,
    /// Tab stop width in columns.
    pub tab_stop: usize,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            multiline: true,
            enter_newline: true,
            history_arrows: false,
            wrap: WrapMode::Soft,
            auto_grow: false,
            min_height: 1,
            max_height: None,
            mode: EditMode::Text,
            interaction: Interaction::Edit,
            line_numbers: LineNumbers::None,
            tab_stop: 4,
        }
    }
}

impl EditorConfig {
    /// Construct a default editor configuration.
    pub fn new() -> Self {
        Self::default()
    }

    /// Configure multiline behavior.
    #[must_use]
    pub fn with_multiline(mut self, multiline: bool) -> Self {
        self.multiline = multiline;
        self
    }

    /// Configure whether Enter adds a line to multi-line content.
    #[must_use]
    pub fn with_enter_newline(mut self, enter_newline: bool) -> Self {
        self.enter_newline = enter_newline;
        self
    }

    /// Configure whether Up and Down reach the application's bindings to
    /// step through a history.
    #[must_use]
    pub fn with_history_arrows(mut self, history_arrows: bool) -> Self {
        self.history_arrows = history_arrows;
        self
    }

    /// Configure wrapping mode.
    #[must_use]
    pub fn with_wrap(mut self, wrap: WrapMode) -> Self {
        self.wrap = wrap;
        self
    }

    /// Configure auto-grow behavior.
    #[must_use]
    pub fn with_auto_grow(mut self, auto_grow: bool) -> Self {
        self.auto_grow = auto_grow;
        self
    }

    /// Configure the minimum height.
    #[must_use]
    pub fn with_min_height(mut self, min_height: u32) -> Self {
        self.min_height = min_height;
        self
    }

    /// Configure the maximum height.
    #[must_use]
    pub fn with_max_height(mut self, max_height: Option<u32>) -> Self {
        self.max_height = max_height;
        self
    }

    /// Configure the edit mode.
    #[must_use]
    pub fn with_mode(mut self, mode: EditMode) -> Self {
        self.mode = mode;
        self
    }

    /// Configure whether the editor edits, views, or only displays its text.
    #[must_use]
    pub fn with_interaction(mut self, interaction: Interaction) -> Self {
        self.interaction = interaction;
        self
    }

    /// Configure line number rendering.
    #[must_use]
    pub fn with_line_numbers(mut self, line_numbers: LineNumbers) -> Self {
        self.line_numbers = line_numbers;
        self
    }

    /// Configure the tab stop width.
    #[must_use]
    pub fn with_tab_stop(mut self, tab_stop: usize) -> Self {
        self.tab_stop = tab_stop.max(1);
        self
    }
}
