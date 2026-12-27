//! Script observation reads retain one immutable publication until an explicit
//! flush.

#[cfg(test)]
mod tests {
    use canopy::{
        CanopyBuilder, ViewContext, Widget,
        commands::ArgValue,
        derive_commands,
        error::Result,
        geom::{Line, Size},
        input::mouse::ScrollTrack,
        layout::{FrameInsets, FrameMode, Layout, ScrollAxis},
        render::{EdgeStroke, Pattern, Render, Side},
        runtime::{FrameInfo, WidgetSemantics},
    };

    struct Label {
        text: String,
    }

    #[derive_commands]
    impl Label {
        #[command]
        fn rename(&mut self, text: String) {
            self.text = text;
        }
    }

    impl Widget for Label {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn render(&mut self, render: &mut Render, _view: &dyn ViewContext) -> Result<()> {
            render.text("text", Line::new(0, 0, 8), &self.text)
        }

        fn semantics(&self, _view: &dyn ViewContext) -> Result<WidgetSemantics> {
            Ok(WidgetSemantics {
                label: Some(self.text.clone()),
                ..WidgetSemantics::default()
            })
        }
    }

    #[test]
    fn snapshot_records_stay_detached_across_mutation_and_flush() -> Result<()> {
        let mut canopy = CanopyBuilder::new()
            .configure(|setup| setup.add_commands::<Label>())
            .build()?;
        canopy.replace_root(Label { text: "old".into() })?;
        assert!(canopy.snapshot().is_none());
        canopy.set_screen_size(Size::new(8, 2))?;
        assert_eq!(
            canopy.eval_script(
                r#"
            local old = canopy.snapshot()
            if old == nil then error("first eval must prepare") end
            canopy.assert(old.frame_mode == "precise" and #old.borders == 0)
            canopy.assert(canopy.capture().borders == nil)
            canopy.assert(old.nodes[1].semantics.label == "old")
            canopy.run(command.label.rename("new"), canopy.root())
            local pending = canopy.snapshot()
            if pending == nil then error("publication disappeared") end
            canopy.assert(pending.frame_id == old.frame_id)
            canopy.assert(pending.nodes[1].semantics.label == "old")
            canopy.prepare()
            local fresh = canopy.snapshot()
            if fresh == nil then error("flush must publish") end
            canopy.assert(fresh.frame_id > old.frame_id)
            canopy.assert(fresh.nodes[1].semantics.label == "new")
            canopy.assert(fresh.cells[1][1].text == "n")
            canopy.assert(old.nodes[1].semantics.label == "old")
            canopy.assert(old.cells[1][1].text == "o")
            fresh.nodes[1].semantics.label = "local change"
            local again = canopy.snapshot()
            if again == nil then error("publication disappeared") end
            canopy.assert(again.nodes[1].semantics.label == "new")
            canopy.assert(again.frame_id == fresh.frame_id)
            return true
        "#
            )?,
            ArgValue::Bool(true)
        );
        Ok(())
    }

    struct Framed;

    impl Widget for Framed {
        fn layout(&self) -> Layout {
            Layout::fill().frame(FrameInsets {
                header: true,
                vertical: true,
                ..FrameInsets::outline()
            })
        }

        fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
            let Some(layout) = ctx.view().frame else {
                return Ok(());
            };
            render.text("text", Line::new(0, 1, 3), "abc")?;
            let outline = render.outline(layout.outer, [Some(128); 4]);
            let stroke = EdgeStroke {
                style: "text",
                width: 32,
                pattern: Pattern::Solid,
                priority: 7,
                gutter: false,
            };
            render.edge(outline, Side::Top, 0..layout.outer.w, stroke);
            render.edge(outline, Side::Left, 0..layout.outer.h, stroke);
            Ok(())
        }

        fn owns_scrollbars(&self) -> bool {
            true
        }

        fn scroll_tracks(&self, ctx: &dyn ViewContext) -> Result<Vec<ScrollTrack>> {
            let Some(frame) = ctx.view().frame else {
                return Ok(Vec::new());
            };
            let gutter = frame.vertical;
            Ok(vec![ScrollTrack {
                owner: ctx.node_id(),
                target: ctx.node_id(),
                axis: ScrollAxis::Vertical,
                edge: gutter.right(),
                gutter: Some(gutter),
                start: gutter.tl.y,
                len: gutter.h,
                exposed_start: gutter.tl.y * 2,
                exposed_end: gutter.bottom() * 2,
                thumb_start: gutter.tl.y,
                thumb_len: 1,
                thumb_only: false,
            }])
        }

        fn semantics(&self, ctx: &dyn ViewContext) -> Result<WidgetSemantics> {
            let frames = ctx.view().frame.map(|layout| FrameInfo {
                layout,
                target: Some(ctx.node_id()),
                header_start: "long/path/to/file.txt".into(),
                header_end: "● edited".into(),
                ..FrameInfo::default()
            });
            Ok(WidgetSemantics {
                frames: Vec::from_iter(frames),
                ..WidgetSemantics::default()
            })
        }
    }

    #[test]
    fn a_snapshot_keeps_the_full_captions_and_resolved_body() -> Result<()> {
        let mut canopy = CanopyBuilder::new().build()?;
        canopy.replace_root(Framed)?;
        canopy.set_frame_mode(FrameMode::Gutters);
        canopy.set_screen_size(Size::new(8, 4))?;
        assert_eq!(
            canopy.eval_script(
                r#"
                local snapshot = assert(canopy.snapshot())
                canopy.assert(canopy.shows("abc"))
                local captured = assert(canopy.capture().borders)
                canopy.assert(#captured == #snapshot.borders and #captured > 1)
                local corner = false
                for i, run in snapshot.borders do
                    canopy.assert(run.x == captured[i].x and run.y == captured[i].y)
                    canopy.assert(run.mask == captured[i].mask and run.len == captured[i].len)
                    canopy.assert(run.vertical == captured[i].vertical)
                    canopy.assert(run.stroke.width == 32 and run.stroke.style == "Solid")
                    canopy.assert(run.stroke.priority == 7 and run.stroke.layer == captured[i].stroke.layer)
                    if run.x == 0 and run.y == 0 then
                        canopy.assert(run.joints == 1 and run.radius == 128)
                        canopy.assert(run.outside ~= nil)
                        corner = true
                    end
                end
                canopy.assert(corner)
                local node = snapshot.nodes[1]
                local frame = node.semantics.frames[1]
                canopy.assert(frame.mode == "gutters")
                canopy.assert(frame.outer.w == 8 and frame.outer.h == 4)
                canopy.assert(frame.content.w == 7 and frame.content.h == 3)
                canopy.assert(frame.content.w == assert(node.content_rect).w)
                canopy.assert(frame.header_start == "long/path/to/file.txt")
                canopy.assert(frame.header_end == "● edited")
                canopy.assert(frame.target == node.id)
                local track = node.tracks[1]
                canopy.assert(track.target == node.id and track.axis == "vertical")
                canopy.assert(track.edge == 8 and assert(track.gutter).x == 7)
                canopy.assert(track.start == 1 and track.len == 3)
                canopy.assert(track.exposed_start == 2 and track.exposed_end == 8)
                canopy.assert(track.thumb_start == 1 and track.thumb_len == 1)
                for _, run in snapshot.borders do
                    canopy.assert(run.stroke.layer == "Below", "an ordinary outline belongs below text")
                end
                return true
            "#
            )?,
            ArgValue::Bool(true),
        );
        Ok(())
    }

    #[test]
    fn snapshot_is_nil_until_a_viewport_can_be_published() -> Result<()> {
        let mut canopy = CanopyBuilder::new().build()?;
        assert_eq!(
            canopy.eval_script("return canopy.snapshot() == nil")?,
            ArgValue::Bool(true)
        );
        Ok(())
    }
}
