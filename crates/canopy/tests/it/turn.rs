//! Native mutations publish through runtime turns without test-forced
//! rendering.

#[cfg(test)]
mod tests {
    use std::{sync::Arc, time::Duration};

    use canopy::{
        Canopy, CanopyBuilder, Context, EventOutcome, NodeId, TypedId, ViewContext, Widget,
        commands::ArgValue,
        error::{Error, Result},
        geom::{Line, PointI32, Size},
        input::{Event, key, mouse},
        layout::Layout,
        render::Render,
        runtime::{TurnError, TurnInput},
        script::EvalRequest,
        testing::ManualClock,
    };

    struct TextWidget {
        text: String,
    }

    impl Widget for TextWidget {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn render(&mut self, render: &mut Render, _ctx: &dyn ViewContext) -> Result<()> {
            render.text("text", Line::new(0, 0, 8), &self.text)
        }

        fn accepts_key(&self, key: key::Key, _ctx: &dyn ViewContext) -> bool {
            key == 'f'
        }

        fn on_key(&mut self, _key: key::Key, _ctx: &mut dyn Context) -> Result<()> {
            self.text = "failed".into();
            Err(Error::Internal("input failed".into()))
        }

        fn on_event(&mut self, event: &Event, _ctx: &mut dyn Context) -> Result<EventOutcome> {
            let gained = matches!(event, Event::FocusGained);
            if gained {
                self.text = "gained".into();
            }
            Ok(EventOutcome::from_handled(gained))
        }
    }

    #[test]
    fn native_mutations_and_failed_callbacks_publish_the_retained_state() -> Result<()> {
        let mut canopy = CanopyBuilder::new().build()?;
        let widget = canopy.replace_root(TextWidget { text: "old".into() })?;
        canopy.set_screen_size(Size::new(8, 3))?;
        assert!(canopy.turn(TurnInput::Prepare)?.frame.is_some());
        for (text, fail) in [("new", false), ("failed", true)] {
            let result = canopy.with_root_context(|ctx| {
                ctx.with_widget_mut(widget, |widget: &mut TextWidget, _| {
                    widget.text = text.into();
                    if fail {
                        Err(Error::Invalid("callback failed".into()))
                    } else {
                        Ok(())
                    }
                })
            });
            assert_eq!(result.is_err(), fail);
            assert!(canopy.turn(TurnInput::Prepare)?.frame.is_some());
            let snapshot = canopy.snapshot().expect("published cells");
            let buffer = &snapshot.buffer;
            assert_eq!(
                buffer.screen_text().lines().next().unwrap().trim_end(),
                text
            );
            assert!(canopy.turn(TurnInput::Prepare)?.frame.is_none());
        }
        Ok(())
    }

    #[test]
    fn focus_gained_reaches_a_widget_through_a_turn() -> Result<()> {
        let mut canopy = CanopyBuilder::new().build()?;
        canopy.replace_root(TextWidget {
            text: "waiting".into(),
        })?;
        canopy.set_screen_size(Size::new(8, 3))?;
        canopy.turn(TurnInput::Prepare)?;
        let outcome = canopy.turn(TurnInput::Events(vec![Event::FocusGained]))?;
        assert!(outcome.frame.is_some());
        let snapshot = canopy.snapshot().expect("published cells");
        assert_eq!(
            snapshot
                .buffer
                .screen_text()
                .lines()
                .next()
                .unwrap()
                .trim_end(),
            "gained"
        );
        Ok(())
    }

    #[test]
    fn read_only_access_does_not_schedule_publication() -> Result<()> {
        let mut canopy = CanopyBuilder::new().build()?;
        let widget = canopy.replace_root(TextWidget {
            text: "visible".into(),
        })?;
        canopy.set_screen_size(Size::new(8, 3))?;
        assert!(canopy.turn(TurnInput::Prepare)?.frame.is_some());
        canopy.with_root_view(|ctx| {
            assert!(ctx.view_of(widget).is_some());
            ctx.with_widget(widget, |widget: &TextWidget| {
                assert_eq!(widget.text, "visible");
                Ok(())
            })
        })?;
        assert!(canopy.turn(TurnInput::Prepare)?.frame.is_none());
        Ok(())
    }

    /// A widget that collapses itself.
    struct Folded;

    impl Widget for Folded {
        fn layout(&self) -> Layout {
            Layout::fill().collapsed(true)
        }
    }

    #[test]
    fn a_snapshot_reports_a_collapsed_subtree_as_not_displayed() -> Result<()> {
        let mut canopy = CanopyBuilder::new().build()?;
        canopy.replace_root(TextWidget {
            text: "root".into(),
        })?;
        let (folded, inner) = canopy.with_root_context(|ctx| {
            let folded = ctx.add_child(ctx.node_id(), Folded)?;
            let text = "inner".into();
            Ok((
                NodeId::from(folded),
                NodeId::from(ctx.add_child(folded, TextWidget { text })?),
            ))
        })?;
        canopy.set_screen_size(Size::new(8, 3))?;
        canopy.turn(TurnInput::Prepare)?;
        let snapshot = canopy.snapshot().expect("published cells");
        for id in [folded, inner] {
            let node = snapshot.nodes.iter().find(|node| node.id == id);
            let node = node.expect("the snapshot holds the node");
            assert!(node.attached);
            assert!(!node.displayed && node.view.is_none());
        }
        Ok(())
    }

    fn eval_app() -> Result<(Canopy, TypedId<TextWidget>, Arc<ManualClock>)> {
        let clock = Arc::new(ManualClock::new());
        let mut canopy = CanopyBuilder::new().build()?;
        canopy.set_clock_for_testing(Arc::clone(&clock))?;
        let widget = canopy.replace_root(TextWidget { text: "old".into() })?;
        canopy.set_screen_size(Size::new(8, 3))?;
        canopy.turn(TurnInput::Prepare)?;
        Ok((canopy, widget, clock))
    }

    /// Return a request that waits for text that no frame shows yet. The limit
    /// of the wait is past every time that a test moves its clock to.
    fn waiting_request(timeout: Option<Duration>) -> EvalRequest {
        EvalRequest {
            source: "return canopy.wait_for(function() \
                     return canopy.screen_text():find(\"ready\", 1, true) ~= nil \
                     end, 60_000)"
                .into(),
            timeout,
        }
    }

    #[test]
    fn parked_screen_wait_completes_after_native_publication() -> Result<()> {
        let (mut canopy, widget, _clock) = eval_app()?;
        let started = canopy.turn(TurnInput::StartEval(waiting_request(None)))?;
        let id = started.started.expect("evaluation accepted");
        assert!(started.completed.is_empty());
        let parked = canopy.turn(TurnInput::Wake)?;
        assert!(parked.completed.is_empty());
        assert!(parked.frame.is_none());
        canopy.with_root_context(|ctx| {
            ctx.update(widget, |widget: &mut TextWidget| {
                widget.text = "ready".into()
            })
        })?;
        let published = canopy.turn(TurnInput::Prepare)?;
        assert!(published.frame.is_some());
        assert!(published.completed.is_empty());
        let resumed = canopy.turn(TurnInput::Wake)?;
        assert_eq!(resumed.completed.len(), 1);
        assert_eq!(resumed.completed[0].id, id);
        assert_eq!(
            resumed.completed[0].result.as_ref().unwrap(),
            &ArgValue::Bool(true)
        );
        assert!(canopy.turn(TurnInput::Wake)?.completed.is_empty());
        Ok(())
    }

    #[test]
    fn active_evaluation_rejects_eval_and_reload_then_cancel_releases_admission() -> Result<()> {
        let (mut canopy, _widget, _clock) = eval_app()?;
        let started = canopy.turn(TurnInput::StartEval(waiting_request(None)))?;
        let id = started.started.unwrap();
        let second = canopy.turn(TurnInput::StartEval(EvalRequest {
            source: "return 7".into(),
            timeout: None,
        }));
        assert!(matches!(
            second,
            Err(TurnError {
                error: Error::ScriptBusy(_),
                exit_code: None
            })
        ));
        assert!(matches!(
            canopy.invalidate_script_modules(None),
            Err(Error::ScriptBusy(_))
        ));
        let cancelled = canopy.turn(TurnInput::CancelEval(id))?;
        assert_eq!(cancelled.completed.len(), 1);
        assert_eq!(cancelled.completed[0].id, id);
        assert!(matches!(
            cancelled.completed[0].result.as_ref(),
            Err(Error::ScriptCancelled)
        ));
        assert!(canopy.turn(TurnInput::CancelEval(id))?.completed.is_empty());
        assert!(canopy.invalidate_script_modules(None).is_ok());
        let restarted = canopy.turn(TurnInput::StartEval(EvalRequest {
            source: "return 7".into(),
            timeout: None,
        }))?;
        assert_ne!(restarted.started, Some(id));
        assert_eq!(restarted.completed.len(), 1);
        assert_eq!(
            restarted.completed[0].result.as_ref().unwrap(),
            &ArgValue::Int(7)
        );
        Ok(())
    }

    #[test]
    fn manual_clock_expires_parked_evaluation_at_its_deadline() -> Result<()> {
        let (mut canopy, _widget, clock) = eval_app()?;
        // The rest of the limit also bounds the run of the script in real time,
        // so it has to leave a loaded host enough.
        let timeout = Duration::from_secs(10);
        let started = canopy.turn(TurnInput::StartEval(waiting_request(Some(timeout))))?;
        let id = started.started.unwrap();
        assert!(started.completed.is_empty());
        clock.advance(Duration::from_secs(9))?;
        assert!(canopy.turn(TurnInput::Wake)?.completed.is_empty());
        clock.advance(Duration::from_secs(1))?;
        let expired = canopy.turn(TurnInput::Wake)?;
        assert_eq!(expired.completed.len(), 1);
        assert_eq!(expired.completed[0].id, id);
        assert!(matches!(
            expired.completed[0].result.as_ref(),
            Err(Error::ScriptTimeout {
                timeout_ms: 10_000,
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn failed_input_publishes_its_widget_mutation_in_the_same_turn() -> Result<()> {
        let (mut canopy, _widget, _clock) = eval_app()?;
        let result = canopy.turn(TurnInput::Events(vec![Event::Key('f'.into())]));
        assert!(result.is_err());
        let text = canopy
            .snapshot()
            .expect("published cells")
            .buffer
            .screen_text();
        assert_eq!(text.lines().next().unwrap().trim_end(), "failed");
        assert!(canopy.turn(TurnInput::Prepare)?.frame.is_none());
        Ok(())
    }

    /// A pane whose frames fail once a key has reached it. `f` also fails the
    /// key itself.
    #[derive(Default)]
    struct Fragile {
        broken: bool,
    }

    impl Widget for Fragile {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn render(&mut self, _render: &mut Render, _ctx: &dyn ViewContext) -> Result<()> {
            if self.broken {
                return Err(Error::Invalid("the frame broke".into()));
            }
            Ok(())
        }

        fn accepts_key(&self, _key: key::Key, _ctx: &dyn ViewContext) -> bool {
            true
        }

        fn on_key(&mut self, key: key::Key, _ctx: &mut dyn Context) -> Result<()> {
            self.broken = true;
            if key == 'f' {
                return Err(Error::Internal("the key broke".into()));
            }
            Ok(())
        }
    }

    fn fragile_app() -> Result<Canopy> {
        let mut canopy = CanopyBuilder::new().build()?;
        canopy.replace_root(Fragile::default())?;
        canopy.set_screen_size(Size::new(8, 3))?;
        canopy.turn(TurnInput::Prepare)?;
        Ok(canopy)
    }

    #[test]
    fn a_script_reports_its_own_error_before_that_of_its_last_frame() -> Result<()> {
        for (ending, reported, hidden) in [
            (
                "error('the script broke')",
                "the script broke",
                "the frame broke",
            ),
            ("return 1", "the frame broke", "the script broke"),
        ] {
            let mut canopy = fragile_app()?;
            let source = format!("canopy.send_key('b')\n{ending}");
            let mut outcome = canopy.turn(TurnInput::StartEval(EvalRequest::new(source)))?;
            assert_eq!(outcome.completed.len(), 1, "{ending}");
            let error = outcome.completed.remove(0).result.unwrap_err().to_string();
            assert!(error.contains(reported), "{ending}: {error}");
            assert!(!error.contains(hidden), "{ending}: {error}");
            // The frame is still due, so the next turn reports its failure.
            let Err(next) = canopy.turn(TurnInput::Prepare) else {
                panic!("the frame that failed is prepared again");
            };
            assert!(next.to_string().contains("the frame broke"), "{next}");
        }
        Ok(())
    }

    #[test]
    fn a_turn_reports_the_error_of_its_input_before_that_of_its_frame() -> Result<()> {
        for (key, reported) in [('f', "the key broke"), ('b', "the frame broke")] {
            let Err(error) = fragile_app()?.turn(TurnInput::Events(vec![Event::Key(key.into())]))
            else {
                panic!("the turn of `{key}` fails");
            };
            assert!(error.to_string().contains(reported), "{key}: {error}");
        }
        Ok(())
    }

    /// A pane that counts the presses it receives.
    struct Clicks {
        clicks: usize,
    }

    impl Widget for Clicks {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn on_event(&mut self, event: &Event, _ctx: &mut dyn Context) -> Result<EventOutcome> {
            if matches!(event, Event::Mouse(m) if m.action == mouse::Action::Down) {
                self.clicks += 1;
                return Ok(EventOutcome::Handle);
            }
            Ok(EventOutcome::Ignore)
        }
    }

    /// Two stacked panes. `h` hides the top pane and `c` counts a key.
    #[derive(Default)]
    struct Split {
        top: Option<TypedId<Clicks>>,
        bottom: Option<TypedId<Clicks>>,
        keys: usize,
    }

    impl Widget for Split {
        fn layout(&self) -> Layout {
            Layout::fill()
        }

        fn on_mount(&mut self, ctx: &mut dyn Context) -> Result<()> {
            self.top = Some(ctx.add_child(ctx.node_id(), Clicks { clicks: 0 })?);
            self.bottom = Some(ctx.add_child(ctx.node_id(), Clicks { clicks: 0 })?);
            Ok(())
        }

        fn accepts_key(&self, key: key::Key, _ctx: &dyn ViewContext) -> bool {
            key == 'h' || key == 'c'
        }

        fn on_key(&mut self, key: key::Key, ctx: &mut dyn Context) -> Result<()> {
            if key == 'h' {
                ctx.set_hidden(self.top.expect("mounted"), true)?;
            } else {
                self.keys += 1;
            }
            Ok(())
        }
    }

    fn press_at(x: i32, y: i32) -> Event {
        Event::Mouse(mouse::MouseEvent {
            offset: None,
            action: mouse::Action::Down,
            button: mouse::Button::Left,
            modifiers: key::Empty,
            location: PointI32 { x, y },
        })
    }

    #[test]
    fn an_input_batch_dispatches_every_event_and_publishes_one_frame() -> Result<()> {
        let mut canopy = CanopyBuilder::new().build()?;
        let split = canopy.replace_root(Split::default())?;
        canopy.set_screen_size(Size::new(8, 4))?;
        let prepared = canopy.turn(TurnInput::Prepare)?.frame.expect("first frame");
        let keys = vec![
            Event::Key('c'.into()),
            Event::Key('c'.into()),
            Event::Key('c'.into()),
        ];
        let batch = canopy.turn(TurnInput::Events(keys))?;
        assert_eq!(batch.frame.map(|frame| frame.0), Some(prepared.0 + 1));
        let counted =
            canopy.with_root_context(|ctx| ctx.update(split, |split: &mut Split| split.keys))?;
        assert_eq!(counted, 3);
        Ok(())
    }

    #[test]
    fn an_input_batch_settles_layout_before_each_mouse_event() -> Result<()> {
        let mut canopy = CanopyBuilder::new().build()?;
        let split = canopy.replace_root(Split::default())?;
        canopy.set_screen_size(Size::new(8, 4))?;
        canopy.turn(TurnInput::Prepare)?;
        // The top pane covers the first two rows until `h` hides it. The bottom
        // pane then fills the root, so the press lands on it.
        canopy.turn(TurnInput::Events(vec![
            Event::Key('h'.into()),
            press_at(0, 0),
        ]))?;
        let clicks = canopy.with_root_context(|ctx| {
            ctx.with_widget_mut(split, |split: &mut Split, ctx| {
                let top = split.top.expect("mounted");
                let bottom = split.bottom.expect("mounted");
                let top = ctx.update(top, |pane: &mut Clicks| pane.clicks)?;
                let bottom = ctx.update(bottom, |pane: &mut Clicks| pane.clicks)?;
                Ok((top, bottom))
            })
        })?;
        assert_eq!(clicks, (0, 1));
        Ok(())
    }
}
