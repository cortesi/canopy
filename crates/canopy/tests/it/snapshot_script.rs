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
        layout::{FrameInsets, FrameMode, Layout},
        render::Render,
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
                local node = snapshot.nodes[1]
                local frame = node.semantics.frames[1]
                canopy.assert(frame.mode == "gutters")
                canopy.assert(frame.outer.w == 8 and frame.outer.h == 4)
                canopy.assert(frame.content.w == 7 and frame.content.h == 3)
                canopy.assert(frame.content.w == assert(node.content_rect).w)
                canopy.assert(frame.header_start == "long/path/to/file.txt")
                canopy.assert(frame.header_end == "● edited")
                canopy.assert(frame.target == node.id)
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
