//! Built-in widgets for canopy applications.
//!
//! This crate provides a collection of reusable widgets for building terminal
//! user interfaces with canopy.

/// A centred row of buttons, each of which gives one answer.
mod answers;
/// Large text in a built-in pixel font.
mod big_text;
/// Border widget with customizable glyphs.
mod border;
/// Button widget with command dispatch.
mod button;
pub mod chart;
/// Multi-click tracker shared by editor and terminal.
mod click;
/// Stacked columns above and below an axis, with a cursor.
mod column_chart;
/// Panes side by side with scroll position dividers.
mod columns;
/// Modal question with labelled answers.
mod confirm;
/// Layout-only container.
mod container;
/// The notice of a copy.
mod copied;
/// Framed panel centred over the view.
mod dialog;
pub mod diff;
/// Diff view widget over the line-diff row model.
mod diff_view;
/// One-line choice whose items open in a popup.
mod dropdown;
pub mod editor;
/// ASCII font rasterization helpers.
#[cfg(feature = "graphics")]
pub mod font;
/// Banner widget that renders ASCII fonts.
#[cfg(feature = "graphics")]
mod font_banner;
pub mod format;
/// Scrollable frame container.
mod frame;
mod frame_paint;
mod frame_spec;
pub mod fuzzy;
/// Contextual key-binding help widgets.
mod help;
pub mod highlight;
/// Image rendering widget.
#[cfg(feature = "graphics")]
mod image_view;
/// Text input widget.
mod input;
/// Experimental inspector overlay internals.
#[cfg(feature = "devtools")]
mod inspector;
/// Keyed child reconciler used by List.
mod keyed;
/// The items of a list: their labels, their keys, and their drawing.
mod label;
/// Typed list container with selection.
mod list_view;
pub mod menu;
/// One-row gauge over a track, with markers.
mod meter;
pub mod mosaic;
/// The notice log panel that the root opens for review.
mod notice_log;
/// A small application under the root, for notice tests.
#[cfg(test)]
mod notice_test_support;
pub mod paged;
/// The command palette, which Root owns.
mod palette;
/// A column that paints the ground of a pane.
mod pane;
/// Modal filtered list of items.
mod picker;
/// Modal dialog that asks for one line of text.
mod prompt;
pub mod regex_search;
/// Application root widget.
mod root;
pub mod rows;
/// Shared line painter for Editor and DiffView.
mod run_paint;
/// Scrolling container.
mod scroll;
pub mod scrollbar;
/// One-row search field with what the search found.
mod search_bar;
/// One row under search results that says what the search found.
mod search_progress;
/// Selection widget.
mod selector;
/// One line of spans in their own styles, with an optional fill.
mod spans;
/// Small series of values as bars or a braille line.
mod sparkline;
/// Frames for a busy indicator.
mod spinner;
/// Single-line status bar.
mod status_bar;
mod status_line;
pub mod table;
/// Read-only searchable table that flows into its width.
mod table_reader;
/// Interactive spreadsheet-style table surface.
mod table_view;
/// Tabbed pages beneath a tab bar.
mod tabs;
#[cfg(feature = "terminal-widget")]
pub mod terminal;
/// Multiline text widget.
mod text;
/// Shared text editing machinery for Input and Editor.
mod text_buffer;
/// The toast stack that the root draws over the application.
mod toast;
pub mod view_search;

pub use answers::{Answer, Answers};
pub use big_text::{BigFace, BigGrid, BigSize, BigText, BigWeight};
pub use border::{Border, BoxGlyphs};
pub use button::{Button, ButtonLook};
pub use canopy::layout::CaptionPlacement;
pub use column_chart::ColumnChart;
pub use columns::Columns;
pub use confirm::{Closing, Confirm, ConfirmRequest, Tone};
pub use container::Container;
pub use copied::copied_notice;
pub use dialog::Dialog;
pub use diff_view::DiffView;
pub use dropdown::Dropdown;
pub use editor::widget::Editor;
#[cfg(feature = "graphics")]
pub use font_banner::FontBanner;
pub use frame::Frame;
pub use frame_spec::{
    Band, Caption, Corner, Corners, FrameError, FrameSpec, JunctionGlyphs, Pattern, Radius, Sides,
    Track, Width,
};
/// The image types that image views draw, so a caller needs no `image`
/// dependency of its own.
#[cfg(feature = "graphics")]
pub use image;
#[cfg(feature = "graphics")]
pub use image_view::{
    DecodedImage, ImagePreview, ImageView, MatchedMosaic, ZoomDirection, image_cells, is_svg_path,
    read_preview,
};
pub use input::{CLEAR_INTENT, Input, ValueExposure, paste_line, register_clear_intent};
pub use keyed::KeyedChildren;
pub use label::{ItemLabel, ItemVisibility};
pub use list_view::{List, Selectable};
pub use menu::widget::{Menu, MenuItem, MenuRequest, MenuRow};
pub use meter::{Meter, MeterLook};
pub use pane::{Pane, PaneKeys, pane_has_keys};
pub use picker::{Picker, PickerFilter, PickerList, PickerQuery, PickerRequest};
pub use prompt::{Prompt, PromptRequest};
pub use root::Root;
pub use scroll::Scroll;
pub use search_bar::SearchBar;
pub use search_progress::SearchProgress;
pub use selector::Selector;
pub use spans::Spans;
pub use sparkline::Sparkline;
pub use spinner::Spinner;
pub use status_bar::{KeyHint, StatusBar};
pub use status_line::StatusLine;
pub use table_reader::TableReader;
pub use table_view::TableView;
pub use tabs::{TabBar, Tabs, TabsLook};
#[cfg(feature = "terminal-widget")]
pub use terminal::widget::Terminal;
pub use text::{CanvasWidth, Text};

/// List's supporting types.
pub mod list {
    pub use crate::list_view::AutoKey;
}

#[cfg(test)]
mod adaptive_tests;
#[cfg(test)]
#[cfg(feature = "terminal-widget")]
mod frame_output_tests;
#[cfg(test)]
mod remount_test_support;
#[cfg(test)]
mod render_tests;
#[cfg(test)]
mod scrolling_tests;
#[cfg(test)]
mod semantics_test_support;
