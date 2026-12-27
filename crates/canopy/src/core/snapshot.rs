//! Owned observations of one successfully prepared frame.

use std::{collections::HashMap, sync::Arc};

use super::{
    context::CoreViewContext,
    cursor::CursorSnapshot,
    termbuf::TermBuf,
    view::View,
    world::{Core, WidgetOperation},
};
use crate::{
    NodeId, NodeName,
    commands::{ArgValue, CommandStatus},
    error::Result,
    geom::{Rect, Size},
    input::mouse::ScrollTrack,
    layout::{FrameLayout, FrameMode},
    runtime::FrameId,
    tree::NodeIdentity,
};

/// One frame of a widget. A multi-pane container reports a frame per pane.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrameInfo {
    /// The resolved rectangles, relative to the widget's outer origin.
    pub layout: FrameLayout,
    /// The node inside this frame, when it has one.
    pub target: Option<NodeId>,
    /// Full header title before fitting.
    pub header_start: String,
    /// Full label at the end of the header.
    pub header_end: String,
    /// Full footer title before fitting.
    pub footer_start: String,
    /// Full label at the end of the footer.
    pub footer_end: String,
}

/// Optional application observations, without arbitrary widget serialization.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WidgetSemantics {
    /// Application role independent of structural wrappers.
    pub role: Option<String>,
    /// Human-readable accessible label.
    pub label: Option<String>,
    /// Explicitly exposed value; sensitive values must be omitted.
    pub value: Option<String>,
    /// Whether this widget is selected, when applicable.
    pub selected: Option<bool>,
    /// The items under a collection's selection cursor, each by its stable
    /// application key, or by its index from 0 if the items have no keys.
    pub selected_keys: Vec<ArgValue>,
    /// Stable application keys a collection has checked, in display order. The
    /// choice of a selector counts as checked.
    pub checked_keys: Vec<ArgValue>,
    /// Visible frames in pane order, with the full text of each caption.
    pub frames: Vec<FrameInfo>,
    /// Availability of the widget's activation command.
    pub activation_status: Option<CommandStatus>,
}

/// Owned identity, geometry, and semantics for one live arena node.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeSnapshot {
    /// Arena identity at publication, retained even after removal.
    pub id: NodeId,
    /// Structural parent at publication.
    pub parent: Option<NodeId>,
    /// Children in source order.
    pub children: Vec<NodeId>,
    /// Widget path name.
    pub name: NodeName,
    /// Explicit application identity.
    pub identity: Option<NodeIdentity>,
    /// Whether the root tree contains this node.
    pub attached: bool,
    /// Attached, and neither the node nor an ancestor is hidden or collapsed.
    pub displayed: bool,
    /// Intersection with the viewport and all ancestor content clips.
    pub intersects_viewport: bool,
    /// Current view geometry, absent when not displayed.
    pub view: Option<View>,
    /// Whether this node owns focus.
    pub focused: bool,
    /// Exposed fragments of this node's scrollbars, in screen coordinates.
    pub tracks: Vec<ScrollTrack>,
    /// Widget-provided observations captured after paint.
    pub semantics: WidgetSemantics,
}

/// Immutable data from one successfully prepared frame.
#[derive(Clone, Debug, PartialEq)]
pub struct FrameSnapshot {
    /// Publication generation shared with turn outcomes.
    pub frame_id: FrameId,
    /// Frame layout used to paint this publication.
    pub frame_mode: FrameMode,
    /// The rendered frame buffer, shared with the backend emitter.
    pub buffer: Arc<TermBuf>,
    /// All live arena nodes, including detached trees.
    pub nodes: Vec<NodeSnapshot>,
    /// Focus owner at publication.
    pub focus: Option<NodeId>,
    /// Cursors the frame painted, the primary cursor first.
    pub cursors: Vec<CursorSnapshot>,
}

impl FrameSnapshot {
    /// Return the screen size: the dimensions of the rendered buffer.
    pub fn size(&self) -> Size {
        self.buffer.size()
    }
}

/// Capture fallible widget observations before replacing any published state.
pub(super) fn capture(
    core: &Core,
    frame_id: FrameId,
    buffer: Arc<TermBuf>,
    cursors: Vec<CursorSnapshot>,
) -> Result<FrameSnapshot> {
    let mut tracks = HashMap::<NodeId, Vec<ScrollTrack>>::new();
    for track in core.scroll_tracks()? {
        tracks.entry(track.owner).or_default().push(track);
    }
    let size = buffer.size();
    let mut nodes = Vec::with_capacity(core.nodes.len());
    let screen = Rect::new(0, 0, size.w, size.h);
    let mut stack: Vec<_> = core
        .nodes
        .iter()
        .filter(|(id, node)| *id != core.root && node.parent.is_none())
        .map(|(id, _)| (id, false, false, None))
        .collect();
    stack.reverse();
    stack.push((core.root, true, true, Some(screen)));
    while let Some((id, attached, parent_displayed, clip)) = stack.pop() {
        let node = &core.nodes[id];
        let displayed = parent_displayed && node.takes_room();
        let intersects_viewport = displayed
            && clip
                .and_then(|clip| node.view.outer.intersect_rect(clip))
                .is_some();
        let child_clip = clip.and_then(|clip| node.view.content.intersect_rect(clip));
        let operation = WidgetOperation::access("semantics");
        let semantics = core
            .with_widget(id, operation, |widget, core| {
                widget.semantics(&CoreViewContext::new(core, id))
            })?
            .map_err(|error| core.widget_operation_error(operation, id, error))?;
        nodes.push(NodeSnapshot {
            id,
            parent: node.parent,
            children: node.children.clone(),
            name: node.name.clone(),
            identity: node.identity.clone(),
            attached,
            displayed,
            intersects_viewport,
            view: displayed.then_some(node.view),
            focused: core.focus == Some(id),
            tracks: tracks.remove(&id).unwrap_or_default(),
            semantics,
        });
        stack.extend(
            node.children
                .iter()
                .rev()
                .map(|child| (*child, attached, displayed, child_clip)),
        );
    }
    Ok(FrameSnapshot {
        frame_id,
        frame_mode: core.frame_mode,
        buffer,
        nodes,
        focus: core.focus,
        cursors,
    })
}
