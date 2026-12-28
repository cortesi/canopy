//! Cell diagnostics. Keep opaque node handles as Luau values while using
//! exactly the same junction encoding as the snapshot and capture APIs.

use std::collections::BTreeMap;

use ruau::declaration::{Alias, Field, Type};

use super::records::{Point, Rect};
use crate::{
    commands::{ArgValue, CommandType, DeclRegistry, ToArgValue, serde_to_arg_value},
    error::Result,
    render::{EdgeRole, SnappedBand},
    runtime::{FrameCellTrace, FrameContent},
};

/// The same probe and selection report returned by the runtime.
fn session(registry: &mut DeclRegistry<'_>) {
    let source = || Type::literals(["synthetic", "unprobed", "fresh", "retained"]);
    let flags = [
        "style",
        "round",
        "priority",
        "outside",
        "radius",
        "offset",
        "junction",
        "arm_colors",
        "overlay_fills",
        "overlay_gap",
        "junction_style",
        "wide_junction",
        "junction_span",
        "junction_stem",
    ];
    registry.framework_alias(Alias::new(
        "FrameSession",
        Type::table([
            Field::new("mode", Type::named("FrameMode")),
            Field::new("headless", Type::Boolean),
            Field::new("preference", Type::literals(["auto", "glyphs"])),
            Field::new("forced_glyphs", Type::Boolean),
            Field::new(
                "fallback",
                Type::literals([
                    "requested",
                    "startup",
                    "incomplete_probe",
                    "missing_feature",
                    "unusable_pitch",
                ])
                .optional(),
            ),
            Field::new(
                "pitch",
                Type::table([
                    Field::new("width", Type::Number),
                    Field::new("height", Type::Number),
                ])
                .optional(),
            ),
            Field::new(
                "pitch_source",
                Type::literals(["reference", "configured", "report", "window", "unavailable"]),
            ),
            Field::new(
                "probe",
                Type::literals(["headless", "activation", "resume", "resize"]),
            ),
            Field::new("complete", Type::Boolean.optional()),
            Field::new("borders_probe", source()),
            Field::new("mouse_probe", source()),
            Field::new("graphics_probe", source()),
            Field::new(
                "features",
                Type::table(flags.map(|name| Field::new(name, Type::Boolean))).optional(),
            ),
            Field::new(
                "mouse",
                Type::literals(["synthetic", "cells", "pixels", "disabled"]),
            ),
            Field::new("sgr", Type::Number.optional()),
            Field::new("pixels", Type::Number.optional()),
            Field::new("pixel_confirmed", Type::Boolean.optional()),
            Field::new("color", Type::Boolean),
            Field::new(
                "graphics",
                Type::table([
                    Field::new("kitty_placeholders", Type::Boolean),
                    Field::new("cell_pixels", Type::Number.array().optional()),
                ]),
            ),
            Field::new("kitty_local_temp_file", Type::Boolean),
            Field::new("kitty_shared_memory", Type::Boolean),
        ]),
    ));
}

/// Type refinement on status exposes the fields of a published sample.
pub(super) fn declarations(registry: &mut DeclRegistry<'_>) {
    session(registry);
    FrameContent::luau_decls(registry);
    EdgeRole::luau_decls(registry);
    registry.framework_alias(Alias::new(
        "FrameBand",
        Type::table([
            Field::new("start", Type::Number).doc("First pixel from the left or top."),
            Field::new("thickness", Type::Number).doc("Full band thickness in pixels."),
        ]),
    ));
    registry.framework_alias(Alias::new(
        "FrameNeighbor",
        Type::table([
            Field::new("point", Type::named("Point")),
            Field::new("content", FrameContent::luau_ty()),
            Field::new("text", Type::String),
            Field::new("rule", Type::named("CapturedJunction").optional()),
        ]),
    ));
    registry.framework_alias(Alias::new(
        "FrameCaption",
        Type::table([
            Field::new("requested", Type::literals(["inline", "separate"])),
            Field::new("effective", Type::literals(["inline", "separate"])),
            Field::new("text", Type::named("Rect")),
            Field::new("tab", Type::named("Rect").optional()),
        ]),
    ));
    let ready = Type::table([
        Field::new("status", Type::literals(["ready"])),
        Field::new("frame_id", Type::Number),
        Field::new("point", Type::named("Point")),
        Field::new("session", Type::named("FrameSession")),
        Field::new("mode", Type::named("FrameMode")),
        Field::new("local_fallback", Type::Boolean),
        Field::new("rule", Type::named("CapturedJunction").optional()),
        Field::new("horizontal", Type::named("FrameBand").optional()),
        Field::new("vertical", Type::named("FrameBand").optional()),
        Field::new("clearance", Type::Number.optional())
            .doc("Requested inner clearance in 1/256 columns."),
        Field::new("gap", Type::Number).doc("Exterior text gap in pixels."),
        Field::new("under", FrameContent::luau_ty()).doc("Before painting this frame."),
        Field::new("content", FrameContent::luau_ty())
            .doc("Ordinary cell under any published rule."),
        Field::new("text", Type::String),
        Field::new("panel", Type::named("NodeId").optional()),
        Field::new("bar", Type::named("NodeId").optional()),
        Field::new("bar_role", EdgeRole::luau_ty().optional()),
        Field::new("stem", Type::named("NodeId").optional()),
        Field::new("stem_role", EdgeRole::luau_ty().optional()),
        Field::new("hit", Type::named("NodeId").optional()),
        Field::new("omissions", Type::String.array()),
        Field::new("caption", Type::named("FrameCaption").optional()),
        Field::new("neighbors", Type::named("FrameNeighbor").array()),
    ]);
    let waiting = Type::table([Field::new("status", Type::literals(["pending", "stale"]))]);
    registry.framework_alias(Alias::new("FrameCellTrace", Type::union([waiting, ready])));
}

/// Build one detached script table, preserving the native node handles.
fn table<const N: usize>(entries: [(&str, ArgValue); N]) -> ArgValue {
    ArgValue::Map(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect::<BTreeMap<_, _>>(),
    )
}

/// Publish only the status until the request is ready.
pub(super) fn cell(trace: FrameCellTrace) -> Result<ArgValue> {
    let cell = match trace {
        FrameCellTrace::Ready(cell) => cell,
        FrameCellTrace::Pending => {
            return Ok(table([("status", "pending".to_owned().to_arg_value())]));
        }
        FrameCellTrace::Stale => return Ok(table([("status", "stale".to_owned().to_arg_value())])),
    };
    let band = |b: SnappedBand| {
        table([
            ("start", b.start.to_arg_value()),
            ("thickness", b.thickness.to_arg_value()),
        ])
    };
    let caption = cell.caption.as_ref().map(|c| {
        table([
            ("requested", c.requested.clone().to_arg_value()),
            ("effective", c.effective.clone().to_arg_value()),
            ("text", Rect::from(c.text).to_arg_value()),
            ("tab", c.tab.map(Rect::from).to_arg_value()),
        ])
    });
    let neighbors = cell
        .neighbors
        .iter()
        .map(|n| {
            Ok(table([
                ("point", Point::from(n.point).to_arg_value()),
                ("content", n.content.to_arg_value()),
                ("text", n.text.clone().to_arg_value()),
                ("rule", serde_to_arg_value(n.rule)?),
            ]))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(table([
        ("status", "ready".to_owned().to_arg_value()),
        ("frame_id", cell.frame_id.0.to_arg_value()),
        ("point", Point::from(cell.point).to_arg_value()),
        ("session", serde_to_arg_value(cell.session)?),
        ("mode", cell.mode.to_arg_value()),
        ("local_fallback", cell.local_fallback.to_arg_value()),
        ("rule", serde_to_arg_value(cell.rule)?),
        ("horizontal", cell.horizontal.map(band).to_arg_value()),
        ("vertical", cell.vertical.map(band).to_arg_value()),
        ("clearance", cell.clearance.to_arg_value()),
        ("gap", cell.gap.to_arg_value()),
        ("under", cell.under.to_arg_value()),
        ("content", cell.content.to_arg_value()),
        ("text", cell.text.clone().to_arg_value()),
        ("panel", cell.panel.to_arg_value()),
        ("bar", cell.bar.to_arg_value()),
        ("bar_role", cell.bar_role.to_arg_value()),
        ("stem", cell.stem.to_arg_value()),
        ("stem_role", cell.stem_role.to_arg_value()),
        ("hit", cell.hit.to_arg_value()),
        ("omissions", cell.omissions.clone().to_arg_value()),
        ("caption", caption.to_arg_value()),
        ("neighbors", neighbors.to_arg_value()),
    ]))
}
