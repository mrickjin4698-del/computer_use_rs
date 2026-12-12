//! Plan the complete batch before dispatch. A later invalid action must not
//! leave the caller guessing whether earlier steps already ran.

use super::*;
use alice_computer_use_broker::DesktopLeaseRef;

struct Batch<'a> {
    actions: &'a [Value],
    target: Option<WindowId>,
    capture_id: Option<&'a str>,
    mode: ComputerExecutionMode,
    needs_frame: bool,
    include_image: bool,
    details: bool,
    browser: Option<browser_desktop::Guard>,
}

impl<'a> Batch<'a> {
    fn parse(args: &'a ObjectArgs) -> Result<Self, Value> {
        let actions = args.array("actions")?;
        if !(1..=64).contains(&actions.len()) {
            return Err(tool_error(
                "INVALID_ARGUMENTS",
                "actions must contain 1 to 64 items",
            ));
        }
        let needs_frame = actions.iter().any(action_requires_frame);
        let screenshot = actions.iter().any(|action| action["type"] == "screenshot");
        let capture_id = match args.value.get("capture_id") {
            None => None,
            Some(value) => {
                let id = value.as_str().filter(|id| !id.is_empty()).ok_or_else(|| {
                    tool_error("INVALID_ARGUMENTS", "capture_id must be a non-empty string")
                })?;
                if actions.len() != 1 || !needs_frame {
                    return Err(tool_error(
                        "INVALID_ARGUMENTS",
                        "capture_id requires exactly one pointer action",
                    ));
                }
                Some(id)
            }
        };
        Ok(Self {
            actions,
            browser: browser_desktop::Guard::parse(
                args,
                actions.iter().any(action_requires_execution),
            )?,
            target: args.optional_string("window_id")?.map(WindowId::new),
            mode: args.execution_mode()?,
            capture_id,
            needs_frame,
            include_image: args.boolean("include_screenshot", needs_frame || screenshot)?,
            details: args.boolean("include_action_details", false)?,
        })
    }

    fn parse_step(
        &self,
        index: usize,
        frame: Option<&CaptureFrameMetadata>,
        target: Option<WindowId>,
    ) -> Result<ComputerUseStep, Value> {
        let step =
            parse_computer_use_action(&self.actions[index], frame, target).map_err(|error| {
                tool_error(
                    "INVALID_ACTION",
                    format!("actions[{index}]: {}", tool_error_message(error)),
                )
            })?;
        if let ComputerUseStep::Actions(actions) = &step {
            for action in actions {
                if self.browser.is_some() && action_changes_foreground(action) {
                    return Err(tool_error(
                        "INVALID_ACTION",
                        "Browser-bound input cannot use global desktop shortcuts",
                    ));
                }
                check_background_action(self.mode, Some(action))?;
            }
        }
        Ok(step)
    }

    fn plan(
        &self,
        frame: Option<&CaptureFrameMetadata>,
        target: Option<WindowId>,
    ) -> Result<Vec<ComputerUseStep>, Value> {
        (0..self.actions.len())
            .map(|index| self.parse_step(index, frame, target.clone()))
            .collect()
    }
}

fn wait_result(index: usize, duration: Duration) -> Value {
    std::thread::sleep(duration);
    json!({"index":index, "type":"wait", "status":"performed", "duration_ms":duration.as_millis()})
}

fn screenshot_result(index: usize, enabled: bool) -> Value {
    json!({"index":index, "type":"screenshot", "status": if enabled { "deferred_to_batch_output" } else { "skipped" }})
}

fn with_progress(mut error: Value, results: Vec<Value>) -> Value {
    // A failure to rebind or encode the final PNG cannot undo an action.
    // Preserve the original error and forbid automatic replay of this batch.
    if !results.is_empty() {
        let structured = &mut error["structuredContent"];
        structured["error"]["retryable"] = json!(false);
        structured["actions"] = Value::Array(results);
        error["content"][0]["text"] = Value::String(structured.to_string());
    }
    error
}

impl McpServer {
    pub(super) fn computer_use(&self, arguments: Value) -> Value {
        let mut results = Vec::new();
        match ObjectArgs::new(arguments).and_then(|args| {
            let batch = Batch::parse(&args)?;
            self.run_batch(batch, &mut results)
        }) {
            Ok(response) => response,
            Err(error) => with_progress(error, results),
        }
    }

    fn run_batch(&self, mut batch: Batch<'_>, results: &mut Vec<Value>) -> Result<Value, Value> {
        let needs_execution = batch.actions.iter().any(action_requires_execution);
        let mut source_window = None;
        let (session, frame, target) = if needs_execution {
            // Check malformed keyboard/wait actions and global shortcuts before
            // opening a desktop or taking the lease, even in a mixed batch.
            for (index, action) in batch.actions.iter().enumerate() {
                if !action_requires_frame(action) {
                    batch.parse_step(index, None, None)?;
                }
            }
            if let Some(guard) = &batch.browser {
                guard.preflight(self, batch.target.as_ref())?;
            }
            let capture = self.take_capture(batch.capture_id)?;
            if let Some(source) = &capture {
                let target = source.target_id();
                if batch.target.as_ref().is_some_and(|id| *id != target) {
                    return Err(tool_error(
                        "STALE_CAPTURE",
                        "window_id does not match the captured target",
                    ));
                }
                if source.scope() == CaptureScope::Window {
                    if batch.mode == ComputerExecutionMode::TakeoverOnly {
                        return Err(tool_error(
                            "INVALID_ARGUMENTS",
                            "Window captures require background input",
                        ));
                    }
                    // A display click here could hit an entirely different app.
                    batch.mode = ComputerExecutionMode::BackgroundOnly;
                    source_window = Some(target.clone());
                }
                batch.target = Some(target);
            }
            if cfg!(windows)
                && batch.mode == ComputerExecutionMode::BackgroundOnly
                && batch.needs_frame
                && source_window.is_none()
            {
                return Err(tool_error(
                    "BACKGROUND_UNAVAILABLE",
                    "Use a window screenshot capture_id for Windows background pointer input",
                ));
            }
            let session = self.session()?;
            let lease = self
                .broker
                .acquire_desktop_lease(&session)
                .map_err(|error| tool_broker_error(&error))?;
            let dispatched = self.dispatch_batch(&batch, &session, &lease, capture, results);
            let _ = self.broker.release_desktop_lease(&lease);
            let (frame, target) = dispatched?;
            (Some(session), frame, target)
        } else {
            for (index, step) in batch.plan(None, None)?.into_iter().enumerate() {
                results.push(match step {
                    ComputerUseStep::Wait(duration) => wait_result(index, duration),
                    ComputerUseStep::Screenshot => screenshot_result(index, batch.include_image),
                    ComputerUseStep::Actions(_) => {
                        return Err(tool_error("INVALID_ACTION", "Expected a read-only step"))
                    }
                });
            }
            (None, None, batch.target.clone())
        };
        let output = if batch.include_image {
            let session = match session {
                Some(session) => session,
                None => self.session()?,
            };
            Some(if let Some(window) = source_window {
                self.capture_encoded_window(&session, &window)?
            } else {
                let screen = batch
                    .capture_id
                    .and_then(|_| frame.as_ref().map(|frame| frame.display_id.clone()));
                self.capture_encoded_frame(&session, screen, target.as_ref())?
            })
        } else {
            None
        };
        Ok(self.computer_use_output(std::mem::take(results), frame.as_ref(), target, output))
    }

    fn dispatch_batch(
        &self,
        batch: &Batch<'_>,
        session: &BrokerSessionRef,
        lease: &DesktopLeaseRef,
        capture: Option<CaptureBinding>,
        results: &mut Vec<Value>,
    ) -> Result<(Option<CaptureFrameMetadata>, Option<WindowId>), Value> {
        let probe = batch.target.is_some()
            || batch.mode == ComputerExecutionMode::BackgroundOnly
            || !batch
                .actions
                .iter()
                .all(action_value_is_transient_dismissal_or_wait);
        let mut context = self
            .broker
            .prepare_execution_batch(
                session,
                lease,
                batch.target.clone(),
                probe,
                background_execution_enabled(batch.mode),
            )
            .map_err(|error| match error.code() {
                "TARGET_FOREGROUND_CHANGED" => tool_error("FOREGROUND_REQUIRED", error.to_string()),
                "INVALID_REQUEST" if capture.is_some() => {
                    tool_error("STALE_CAPTURE", "Captured window is no longer present")
                }
                "INVALID_REQUEST" => tool_error("INVALID_WINDOW", error.to_string()),
                _ => tool_broker_error(&error),
            })?;
        let initial_target = context.target_window_id();
        let mut frame = match capture {
            Some(capture) => Some(capture.bind(self, session, &mut context)?),
            None if batch.needs_frame => Some(self.capture_current_frame(session)?),
            None => None,
        };
        let plan = batch.plan(frame.as_ref(), initial_target.clone())?;
        if batch.browser.is_some() {
            for planned in &plan {
                if let ComputerUseStep::Actions(actions) = planned {
                    for action in actions {
                        browser_desktop::check_points(
                            action,
                            frame.as_ref(),
                            context.target_window(),
                        )?;
                    }
                }
            }
        }
        let initial_frame_id = frame.as_ref().map(|frame| frame.frame_id.clone());
        // System overlays like Spotlight may have no accessible window. Keep
        // their input global only until a new foreground target is observed.
        let mut global_pending = false;
        let mut transition_committed = false;
        for (index, planned) in plan.into_iter().enumerate() {
            let target = context.target_window_id();
            let step = if target != initial_target
                || frame.as_ref().map(|f| &f.frame_id) != initial_frame_id.as_ref()
            {
                batch.parse_step(index, frame.as_ref(), target.clone())?
            } else {
                planned
            };
            let mut rebind = false;
            match step {
                ComputerUseStep::Wait(duration) => {
                    results.push(wait_result(index, duration));
                    rebind = global_pending;
                }
                ComputerUseStep::Screenshot => {
                    results.push(screenshot_result(index, batch.include_image));
                }
                ComputerUseStep::Actions(actions) => {
                    for action in actions {
                        if let Some(guard) = &batch.browser {
                            browser_desktop::check_points(
                                &action,
                                frame.as_ref(),
                                context.target_window(),
                            )?;
                            guard.verify(self, session, context.target_window())?;
                        }
                        let starts = action_changes_foreground(&action);
                        let global = global_pending
                            || starts
                            || (batch.target.is_none()
                                && batch.mode != ComputerExecutionMode::BackgroundOnly
                                && action_is_transient_dismissal(&action));
                        let request = batch_execution_request(
                            if global {
                                clear_window_target(action.clone())
                            } else {
                                action.clone()
                            },
                            if global { None } else { target.clone() },
                            if global {
                                None
                            } else {
                                context.target_application()
                            },
                            global,
                            batch.mode,
                        );
                        let request_id = format!(
                            "mcp-computer-use-{}",
                            self.next_request.fetch_add(1, Ordering::Relaxed)
                        );
                        let result = self
                            .broker
                            .execute_with_profile_in_batch(
                                BrokerExecutionRequest {
                                    request_id: request_id.clone(),
                                    session: session.clone(),
                                    lease: lease.clone(),
                                    execution: request,
                                },
                                self.profile,
                                &context,
                            )
                            .map_err(|error| {
                                if matches!(error, BrokerError::ApprovalRequired { .. }) {
                                    self.broker.discard_approval_context(&request_id);
                                }
                                let mut response = tool_broker_error(&error);
                                response["structuredContent"]["error"]["action_index"] =
                                    json!(index);
                                response
                            })?;
                        let outcome = result.final_outcome;
                        let mut summary = json!({
                            "index":index, "type":action_type_name(&action), "outcome":outcome,
                            "verified":result.verification.verified, "fallback_used":result.fallback_used,
                        });
                        if batch.details {
                            summary["result"] = json!(result);
                        }
                        results.push(summary);
                        if outcome != ComputerExecutionOutcome::Performed {
                            let code = if batch.mode == ComputerExecutionMode::BackgroundOnly
                                && outcome == ComputerExecutionOutcome::Unsupported
                            {
                                "BACKGROUND_UNAVAILABLE"
                            } else {
                                "ACTION_FAILED"
                            };
                            let mut error =
                                tool_error(code, format!("actions[{index}] returned {outcome:?}"));
                            error["structuredContent"]["error"]["outcome_unknown"] =
                                json!(outcome == ComputerExecutionOutcome::OutcomeUnknown);
                            return Err(error);
                        }
                        if batch.target.is_none() {
                            if starts && action_opens_transient_overlay(&action) {
                                global_pending = true;
                                transition_committed = false;
                            } else if starts
                                || (global_pending && action_commits_foreground_transition(&action))
                            {
                                rebind = true;
                                transition_committed = !starts;
                                global_pending = !starts;
                            }
                        }
                    }
                }
            }
            if rebind {
                context = self.rebind_batch_context(
                    session,
                    lease,
                    batch.target.clone(),
                    true,
                    target.as_ref(),
                    batch.mode,
                )?;
                if transition_committed {
                    global_pending = context.target_window_id() == target;
                }
            }
            // A trailing screenshot is already captured at output. Refresh a
            // coordinate frame only when another pointer step can use it.
            if ((rebind && !global_pending) || batch.actions[index]["type"] == "screenshot")
                && batch.actions[index + 1..].iter().any(action_requires_frame)
            {
                frame = Some(self.capture_current_frame(session)?);
            }
        }
        Ok((frame, context.target_window_id()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_reference_requires_one_pointer_action_and_never_recaptures() {
        let server = McpServer::new("missing-test-sidecar".into());
        for actions in [
            json!([{"type":"wait","duration_ms":0}]),
            json!([{"type":"type","text":"hello"}]),
            json!([{"type":"click","x":0,"y":0},{"type":"move","x":0,"y":0}]),
        ] {
            let response = server.computer_use(json!({"capture_id":"unknown","actions":actions}));
            assert_eq!(
                response["structuredContent"]["error"]["code"],
                "INVALID_ARGUMENTS"
            );
        }
        let response = server
            .computer_use(json!({"capture_id":"unknown","actions":[{"type":"click","x":0,"y":0}]}));
        assert_eq!(
            response["structuredContent"]["error"]["code"],
            "STALE_CAPTURE"
        );
        assert!(server.session.lock().unwrap().is_none());
    }

    #[test]
    #[cfg(windows)]
    fn windows_background_never_opens_a_display_or_global_input_path() {
        let server = McpServer::new("missing-test-sidecar".into());
        for step in [
            json!({"type":"click","x":4,"y":5}),
            json!({"type":"move","x":4,"y":5}),
            json!({"type":"type","text":"test"}),
            json!({"type":"keypress","keys":["A"]}),
        ] {
            let result = server.computer_use(json!({
                "execution_mode":"background_only","window_id":"inactive","actions":[step]
            }));
            assert_eq!(
                result["structuredContent"]["error"]["code"],
                "BACKGROUND_UNAVAILABLE"
            );
        }
        let result = server.execute(json!({
            "execution_mode":"background_only","intent":{"operation":"focus","element_id":"e"}
        }));
        assert_eq!(
            result["structuredContent"]["error"]["code"],
            "BACKGROUND_UNAVAILABLE"
        );
        assert!(server.session.lock().unwrap().is_none());
    }

    #[test]
    fn strict_mode_refuses_takeover_and_bad_modes_before_opening_the_desktop() {
        let server = McpServer::new("missing-test-sidecar".into());
        let strict = server.computer_use(json!({
            "execution_mode":"background_only",
            "actions":[{"type":"type","text":"hello"},{"type":"keypress","keys":["CMD","space"]}]
        }));
        assert_eq!(
            strict["structuredContent"]["error"]["code"],
            "BACKGROUND_UNAVAILABLE"
        );
        let focus = server.execute(json!({
            "execution_mode":"background_only",
            "intent":{"operation":"focus_window","target_window_id":"w"}
        }));
        assert_eq!(
            focus["structuredContent"]["error"]["code"],
            "BACKGROUND_UNAVAILABLE"
        );
        for mode in [json!(null), json!(true), json!("unknown")] {
            let response = server.computer_use(
                json!({"execution_mode":mode,"actions":[{"type":"wait","duration_ms":0}]}),
            );
            assert_eq!(
                response["structuredContent"]["error"]["code"],
                "INVALID_ARGUMENTS"
            );
        }
        assert!(server.session.lock().unwrap().is_none());
    }

    #[test]
    fn full_plan_rejects_late_errors_and_preserves_secondary_display_coordinates() {
        let mut frame = crate::tests::test_frame();
        frame.display_id = "secondary".into();
        frame.desktop_origin.x = -400.0;
        let args = ObjectArgs::new(json!({"actions":[
            {"type":"click","x":4,"y":3},{"type":"drag","path":[[0,0],[800,0]]}
        ]}))
        .unwrap();
        let error = Batch::parse(&args)
            .unwrap()
            .plan(Some(&frame), None)
            .unwrap_err();
        assert!(tool_error_message(error).contains("actions[1]"));
        let valid = ObjectArgs::new(json!({"actions":[{"type":"move","x":4,"y":3}]})).unwrap();
        let plan = Batch::parse(&valid)
            .unwrap()
            .plan(Some(&frame), None)
            .unwrap();
        let ComputerUseStep::Actions(actions) = &plan[0] else {
            panic!("expected a move")
        };
        let ComputerAction::MovePointer { to } = &actions[0] else {
            panic!("expected a pointer")
        };
        assert_eq!(to.frame_id.as_ref(), Some(&frame.frame_id));
        assert_eq!(to.display_id.as_ref(), Some(&frame.display_id));
    }

    #[test]
    fn output_failures_keep_progress_and_block_batch_replay() {
        let error = with_progress(
            tool_error("NO_FRAME", "output unavailable"),
            vec![json!({"index":0,"outcome":"performed"})],
        );
        assert_eq!(error["structuredContent"]["error"]["code"], "NO_FRAME");
        assert_eq!(error["structuredContent"]["error"]["retryable"], false);
        assert_eq!(
            error["structuredContent"]["actions"][0]["outcome"],
            "performed"
        );
        assert!(error["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("performed"));
    }
}
