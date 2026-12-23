//! The shots that a script records with `canopy.shot`, in the output of its
//! evaluation.

#[cfg(test)]
mod tests {
    use canopy::{
        Canopy, CanopyBuilder, TypedId, ViewContext, Widget,
        commands::ArgValue,
        derive_commands,
        error::Result,
        geom::{Line, Size},
        input::{Event, key::Key},
        layout::Layout,
        render::Render,
        runtime::TurnInput,
        script::{EvalOutcome, EvalRequest, ScriptShot},
    };

    /// One line of text.
    struct Sign(String);

    #[derive_commands]
    impl Sign {
        /// Replace the text.
        #[command]
        fn show(&mut self, text: String) {
            self.0 = text;
        }
    }

    impl Widget for Sign {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn render(&mut self, render: &mut Render, ctx: &dyn ViewContext) -> Result<()> {
            render.text("text", Line::new(0, 0, ctx.view().content.w), &self.0)
        }
    }

    /// Show a sign on a screen of eight by two cells.
    fn sign() -> Result<(Canopy, TypedId<Sign>)> {
        let mut canopy = CanopyBuilder::new()
            .configure(|setup| setup.add_commands::<Sign>())
            .build()?;
        let sign = canopy.replace_root(Sign("start".into()))?;
        canopy.set_screen_size(Size::new(8, 2))?;
        canopy.turn(TurnInput::Prepare)?;
        Ok((canopy, sign))
    }

    /// Return the identity and the first row of each shot.
    fn rows(shots: &[ScriptShot]) -> Vec<(&str, String)> {
        let first = |shot: &ScriptShot| -> String {
            let runs = shot.capture.rows[0].iter();
            runs.map(|run| run.text.as_str()).collect()
        };
        shots
            .iter()
            .map(|shot| (shot.id.as_str(), first(shot).trim_end().to_owned()))
            .collect()
    }

    /// Return the text of the failure of an evaluation.
    fn failure(outcome: &EvalOutcome) -> String {
        let error = outcome.result.as_ref().expect_err("the script fails");
        error.to_string()
    }

    #[test]
    fn a_shot_captures_the_screen_with_the_changes_before_it() -> Result<()> {
        let (mut canopy, _) = sign()?;
        let outcome = canopy.eval(EvalRequest::new(
            r#"
            canopy.shot("first", { title = "First", caption = "The start" })
            sign.show("next")
            canopy.shot("second")
            return 7
            "#,
        ))?;
        assert_eq!(outcome.result?, ArgValue::Int(7));
        let shots = outcome.shots;
        assert_eq!(
            rows(&shots),
            [("first", "start".into()), ("second", "next".into())]
        );
        assert_eq!(shots[0].title.as_deref(), Some("First"));
        assert_eq!(shots[0].caption.as_deref(), Some("The start"));
        assert_eq!(
            (shots[1].title.as_ref(), shots[1].caption.as_ref()),
            (None, None)
        );
        assert_eq!((shots[0].capture.width, shots[0].capture.height), (8, 2));
        Ok(())
    }

    #[test]
    fn a_script_that_fails_keeps_the_shots_that_it_took() -> Result<()> {
        let (mut canopy, _) = sign()?;
        let outcome = canopy.eval(EvalRequest::new(
            r#"
            canopy.shot("before")
            error("the script broke")
            "#,
        ))?;
        assert!(failure(&outcome).contains("the script broke"));
        assert_eq!(rows(&outcome.shots), [("before", "start".into())]);
        Ok(())
    }

    #[test]
    fn a_shot_in_a_nested_binding_belongs_to_the_evaluation() -> Result<()> {
        let (mut canopy, _) = sign()?;
        let outcome = canopy.eval(EvalRequest::new(
            r#"
            canopy.bind({ key = "x", description = "Shoot", action = function()
                canopy.shot("nested")
            end })
            canopy.shot("outer")
            canopy.send_key("x")
            "#,
        ))?;
        assert_eq!(outcome.result?, ArgValue::Null);
        assert_eq!(
            rows(&outcome.shots),
            [("outer", "start".into()), ("nested", "start".into())]
        );
        Ok(())
    }

    #[test]
    fn a_parked_evaluation_keeps_its_shots_apart() -> Result<()> {
        // Two applications park in turn, and a key runs a callback of the
        // first one while it is parked.
        let parked = |canopy: &mut Canopy, id: &str| -> Result<_> {
            let started = canopy.turn(TurnInput::StartEval(EvalRequest::new(format!(
                r#"
                canopy.bind({{ key = "x", description = "Shoot", action = function()
                    canopy.shot("callback")
                end }})
                canopy.shot("{id}")
                canopy.wait_for(function() return canopy.shows("ready") end)
                canopy.shot("{id}-ready")
                "#
            ))))?;
            assert!(started.completed.is_empty(), "the script waits");
            Ok(started.started.expect("the evaluation starts"))
        };
        let ((mut left, left_sign), (mut right, right_sign)) = (sign()?, sign()?);
        let (first, second) = (parked(&mut left, "left")?, parked(&mut right, "right")?);

        left.turn(TurnInput::Events(vec![Event::Key(Key::from('x'))]))?;
        let notices = left.notices();
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(
            notices[0].message.contains("a shot needs an evaluation"),
            "{notices:?}"
        );

        for (canopy, sign, id, name) in [
            (&mut right, right_sign, second, "right"),
            (&mut left, left_sign, first, "left"),
        ] {
            canopy.with_root_context(|ctx| {
                ctx.update(sign, |sign: &mut Sign| sign.0 = "ready".into())
            })?;
            let mut completed = canopy.turn(TurnInput::Prepare)?.completed;
            completed.extend(canopy.turn(TurnInput::Wake)?.completed);
            assert_eq!(completed.len(), 1);
            assert_eq!(completed[0].id, id);
            assert_eq!(
                rows(&completed[0].shots),
                [
                    (name, "start".to_owned()),
                    (&format!("{name}-ready"), "ready".to_owned())
                ]
            );
        }

        // The next evaluation starts without the shots of the last one.
        let next = left.eval(EvalRequest::new(r#"canopy.shot("next")"#))?;
        assert_eq!(rows(&next.shots), [("next", "ready".into())]);
        Ok(())
    }

    #[test]
    fn a_startup_script_takes_no_shot() -> Result<()> {
        let mut canopy = CanopyBuilder::new()
            .configure(|setup| {
                setup.register_startup_script("app", r#"function setup() canopy.shot("start") end"#)
            })
            .build()?;
        canopy.set_screen_size(Size::new(8, 2))?;
        let error = canopy
            .turn(TurnInput::Prepare)
            .err()
            .expect("the startup script fails");
        assert!(
            error.to_string().contains("a shot needs an evaluation"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn an_evaluation_holds_a_bounded_number_of_shots() -> Result<()> {
        let (mut canopy, _) = sign()?;
        let outcome = canopy.eval(EvalRequest::new(
            r#"for index = 1, 257 do canopy.shot(`shot-{index}`) end"#,
        ))?;
        assert!(failure(&outcome).contains("at most 256 shots"));
        assert_eq!(outcome.shots.len(), 256);
        assert_eq!(outcome.shots[255].id, "shot-256");
        Ok(())
    }
}
