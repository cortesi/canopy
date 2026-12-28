//! The places on the screen that scripts name: an area to read, and a cell to
//! point at.

use std::{iter, result::Result as StdResult};

use ruau::vm::{FromLua, RuntimeError, Scope, ScopedValue, Table};

use super::{
    Canopy, NodeId, RectI32, ReentrantCanopyGuard, Result, ScreenCapture, error,
    node_id_from_value, type_mismatch, validate_node_handle,
};
use crate::{
    core::termbuf::TermBuf,
    geom::{self, PointI32, Rect, Size},
};

/// An area of the screen, which a script gives as a `Rect` or a node.
#[derive(Clone, Copy)]
pub(super) enum ScreenArea {
    /// A rectangle of screen cells, which can reach past the screen.
    Rect(RectI32),
    /// The content rectangle of a node.
    Node(NodeId),
}

impl<'s> FromLua<'s> for ScreenArea {
    fn from_lua(value: ScopedValue<'s>, scope: &Scope<'s>) -> StdResult<Self, RuntimeError> {
        match value {
            ScopedValue::Table(table) => read_rect(scope, &table).map(Self::Rect),
            ScopedValue::Userdata(_) => node_id_from_value(scope, value).map(Self::Node),
            other => Err(type_mismatch("Rect | NodeId", other.type_name())),
        }
    }
}

impl ScreenArea {
    /// Return the part of this area that shows on a screen of `size`, or
    /// `None` when no cell of it does. A node shows inside the content of each
    /// of its ancestors. It is an error when the node is removed.
    fn shown(self, canopy: &Canopy, size: Size) -> Result<Option<Rect>> {
        match self {
            Self::Rect(rect) => Ok(rect.intersect_rect(size.rect())),
            Self::Node(node) => {
                validate_node_handle(&canopy.core, node)?;
                Ok(canopy.core.shown_content(node, size))
            }
        }
    }

    /// Return the error that says why no cell of this area shows.
    fn unseen(self, canopy: &Canopy) -> error::Error {
        let core = &canopy.core;
        let (name, cells) = match self {
            Self::Rect(rect) => ("the rectangle".to_string(), rect),
            Self::Node(node) if !core.is_attached_to_root(node) => {
                return error::Error::NodeDetached(node);
            }
            Self::Node(node) => {
                let path = core.path_of(core.root, node);
                let hidden = iter::successors(Some(node), |id| core.nodes[*id].parent)
                    .any(|id| core.nodes[id].hidden);
                if hidden {
                    return error::Error::Invalid(format!("node {path} is hidden"));
                }
                (
                    format!("the content of node {path}"),
                    core.nodes[node].view.content,
                )
            }
        };
        let reason = if cells.is_empty() {
            "empty"
        } else {
            "off the screen"
        };
        error::Error::Invalid(format!("{name} is {reason}"))
    }
}

/// The place of a mouse input, which a script gives as a `ScreenTarget`.
#[derive(Clone, Copy)]
pub(super) enum ScreenTarget {
    /// One cell, on the screen or past it.
    Cell(PointI32),
    /// The middle cell of the part of an area that shows.
    Middle(ScreenArea),
}

impl<'s> FromLua<'s> for ScreenTarget {
    fn from_lua(value: ScopedValue<'s>, scope: &Scope<'s>) -> StdResult<Self, RuntimeError> {
        match value {
            ScopedValue::Table(table) => {
                // A table with an extent is a rectangle, and it needs both.
                let extents: [ScopedValue<'_>; 2] =
                    [table.get(scope, "w")?, table.get(scope, "h")?];
                if extents
                    .iter()
                    .all(|cells| matches!(cells, ScopedValue::Nil))
                {
                    read_cell(scope, &table).map(Self::Cell)
                } else {
                    read_rect(scope, &table).map(|rect| Self::Middle(ScreenArea::Rect(rect)))
                }
            }
            ScopedValue::Userdata(_) => {
                node_id_from_value(scope, value).map(|node| Self::Middle(ScreenArea::Node(node)))
            }
            other => Err(type_mismatch("ScreenTarget", other.type_name())),
        }
    }
}

impl ScreenTarget {
    /// Return the cell of this place in the published frame. It is an error
    /// when it is an area that does not show.
    pub(super) fn cell(self, canopy: &Canopy) -> Result<PointI32> {
        match self {
            Self::Cell(cell) => Ok(cell),
            Self::Middle(area) => {
                let shown = area
                    .shown(canopy, published(canopy)?.size())?
                    .ok_or_else(|| area.unseen(canopy))?;
                Ok(PointI32::try_from(shown.centered(Size::new(1, 1)).tl)?)
            }
        }
    }
}

/// Read one coordinate or extent of a `Rect` or a `Point`.
fn read_field<'s>(
    scope: &Scope<'s>,
    table: &Table<'s>,
    owner: &str,
    name: &str,
) -> StdResult<i64, RuntimeError> {
    let value = table.get::<_, ScopedValue<'_>>(scope, name)?;
    i64::from_lua(value, scope).map_err(|error| {
        RuntimeError::runtime(format!("{owner} field `{name}`: {}", error.message()))
    })
}

/// Read a `Rect`. A coordinate or an extent past the range clamps, because the
/// screen cuts the rectangle, and a negative extent is an empty rectangle.
fn read_rect<'s>(scope: &Scope<'s>, table: &Table<'s>) -> StdResult<RectI32, RuntimeError> {
    let field = |name| read_field(scope, table, "rect", name);
    let top_left = PointI32::from_i64(field("x")?, field("y")?);
    let extent = |cells: i64| u32::try_from(cells.max(0)).unwrap_or(u32::MAX);
    Ok(RectI32::new(
        top_left.x,
        top_left.y,
        extent(field("w")?),
        extent(field("h")?),
    ))
}

/// Read a `Point` as a cell. A coordinate past the range is an error.
fn read_cell<'s>(scope: &Scope<'s>, table: &Table<'s>) -> StdResult<PointI32, RuntimeError> {
    let field = |name| read_field(scope, table, "point", name);
    let (x, y) = (field("x")?, field("y")?);
    match (i32::try_from(x), i32::try_from(y)) {
        (Ok(x), Ok(y)) => Ok(PointI32::new(x, y)),
        _ => Err(
            error::Error::Invalid(geom::Error::CoordinateOutOfRange { x, y }.to_string()).into(),
        ),
    }
}

/// Return the cells of the published frame.
fn published(canopy: &Canopy) -> Result<&TermBuf> {
    canopy
        .published_buf()
        .ok_or_else(|| error::Error::script("screen unavailable before render"))
}

/// Prepare pending changes in a host call. The `on_start` functions of the
/// frame run in its live scope, and their own host calls reach `canopy`.
pub(super) fn prepare(scope: &Scope<'_>, canopy: &mut Canopy) -> Result<()> {
    let _reentrant = ReentrantCanopyGuard::push(canopy);
    canopy.prepare(Some(scope))
}

/// Prepare pending changes, and return the published frame with the part of
/// `area` that shows in it. Without an area, that is the whole screen.
fn read_frame<'c>(
    scope: &Scope<'_>,
    canopy: &'c mut Canopy,
    area: Option<ScreenArea>,
) -> Result<(&'c TermBuf, Option<Rect>)> {
    prepare(scope, canopy)?;
    let canopy = &*canopy;
    let buffer = published(canopy)?;
    let shown = match area {
        Some(area) => area.shown(canopy, buffer.size())?,
        None => Some(buffer.rect()),
    };
    Ok((buffer, shown))
}

/// Prepare pending changes, and return the cells of the first `text` in the
/// part of `within` that shows, as [`TermBuf::find_text`] does.
pub(super) fn find_text(
    scope: &Scope<'_>,
    canopy: &mut Canopy,
    text: &str,
    within: Option<ScreenArea>,
) -> Result<Option<RectI32>> {
    if text.is_empty() || text.contains(['\n', '\r']) {
        return Err(error::Error::Invalid(format!(
            "a text to find is one line and not empty, got {text:?}"
        )));
    }
    let (buffer, within) = read_frame(scope, canopy, within)?;
    within
        .and_then(|within| buffer.find_text(text, within))
        .map(|cells| {
            let tl = PointI32::try_from(cells.tl)?;
            Ok(RectI32 {
                tl,
                w: cells.w,
                h: cells.h,
            })
        })
        .transpose()
}

/// Prepare pending changes, and return the text of the part of `area` that
/// shows, one line for each row.
pub(super) fn screen_text(
    scope: &Scope<'_>,
    canopy: &mut Canopy,
    area: Option<ScreenArea>,
) -> Result<String> {
    let (buffer, shown) = read_frame(scope, canopy, area)?;
    Ok(shown.map_or_else(String::new, |shown| buffer.text_in(shown)))
}

/// Prepare pending changes, and return the frame as styled text.
pub(super) fn screen_capture(scope: &Scope<'_>, canopy: &mut Canopy) -> Result<ScreenCapture> {
    prepare(scope, canopy)?;
    if canopy.core.frame_audit {
        canopy.check_frame_clearance()?;
    }
    Ok(published(canopy)?.capture())
}
