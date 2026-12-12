//! Explicit, non-activating Windows routes. The only operations in this module
//! that can call into the application are window-scoped UIA or a file receiver.
//! In particular a failed pattern never enters the legacy pixel path.

use super::*;
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;

pub(super) use super::uia::spatial::unavailable;
use super::uia::spatial::{Position, VirtualPointer};

enum Operation {
    Pattern(SemanticAction),
    Scroll(Position, ScrollDirection, u32),
    Move,
}

fn changed() -> ComputerError {
    ComputerError::TargetUnavailable("Background target or foreground changed".into())
}

fn owner(hwnd: HWND) -> Result<u32, ComputerError> {
    let mut pid = 0;
    if hwnd.is_invalid()
        || unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) } == 0
        || pid == 0
    {
        return Err(changed());
    }
    Ok(pid)
}

fn bounds(hwnd: HWND) -> Result<RECT, ComputerError> {
    let mut rect = RECT::default();
    // Stay within a visible, enabled, non-minimized top-level window.
    unsafe {
        if GetAncestor(hwnd, GA_ROOT) != hwnd
            || !IsWindowVisible(hwnd).as_bool()
            || !IsWindowEnabled(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
            || GetWindowRect(hwnd, &mut rect).is_err()
            || rect.left >= rect.right
            || rect.top >= rect.bottom
        {
            return Err(changed());
        }
    }
    Ok(rect)
}

pub(super) struct BackgroundTarget {
    pub(super) hwnd: HWND,
    pub(super) pid: u32,
    pub(super) bounds: RECT,
    pub(super) security: SecurityDecision,
    pub(super) foreground: HWND,
    pub(super) foreground_pid: u32,
}

impl BackgroundTarget {
    pub(super) fn bind(
        backend: &WinNativeBackend,
        window: &WindowId,
    ) -> Result<Self, ComputerError> {
        let foreground = unsafe { GetForegroundWindow() };
        let foreground_pid = owner(foreground)?;
        let hwnd = WinNativeBackend::hwnd(window)?;
        let security = backend.security_decision_for_hwnd(hwnd, "background_only")?;
        WinNativeBackend::admit_security(&security)?;
        let pid = security
            .target
            .as_ref()
            .and_then(|p| p.process_id)
            .ok_or_else(changed)?;
        if pid == foreground_pid || pid == unsafe { GetCurrentProcessId() } {
            return Err(unavailable(
                "Select a window of a different, inactive application",
            ));
        }
        let target = Self {
            hwnd,
            pid,
            bounds: bounds(hwnd)?,
            security,
            foreground,
            foreground_pid,
        };
        target.check()?;
        Ok(target)
    }

    pub(super) fn check(&self) -> Result<(), ComputerError> {
        if owner(self.hwnd)? != self.pid
            || bounds(self.hwnd)? != self.bounds
            || owner(self.foreground)? != self.foreground_pid
            || unsafe { GetForegroundWindow() } != self.foreground
        {
            return Err(changed());
        }
        Ok(())
    }
}

fn in_window(bounds: RECT, x: i32, y: i32) -> bool {
    (bounds.left..bounds.right).contains(&x) && (bounds.top..bounds.bottom).contains(&y)
}

impl WinNativeBackend {
    pub(super) fn draw_background_pointer(
        &self,
        session: &ComputerSessionId,
        target: (&WindowId, u32),
        origin: Point,
        width: u32,
        height: u32,
        pixels: &mut [u8],
    ) {
        if let Some(pointer) = self.uia.virtual_positions.get(session) {
            let frame = Rect {
                origin,
                size: Size {
                    width: f64::from(width),
                    height: f64::from(height),
                },
            };
            pointer.draw(target, frame, pixels);
        }
    }

    pub(super) fn execute_background(
        &mut self,
        session: &ComputerSessionId,
        request: &ComputerExecutionRequest,
    ) -> Result<ComputerExecutionResult, ComputerError> {
        let start = Instant::now();
        let window = match &request.intent {
            ComputerExecutionIntent::Pixel {
                action: ComputerAction::DeliverFiles { .. },
                ..
            } => return self.deliver_files_background(session, request),
            ComputerExecutionIntent::Pixel {
                action,
                target_window_id: Some(window),
                target_application: None,
            } if request.strategy != ComputerExecutionStrategy::SemanticOnly
                && action.is_windows_background_candidate() =>
            {
                window.clone()
            }
            ComputerExecutionIntent::Semantic(action)
                if !matches!(action, SemanticAction::Focus { .. })
                    && request.strategy != ComputerExecutionStrategy::PixelOnly =>
            {
                self.uia.element_window(session, action.element_id())?
            }
            _ => {
                return Err(unavailable(
                    "This action has no background UI Automation route",
                ))
            }
        };
        let target = BackgroundTarget::bind(self, &window)?;
        let display = self.primary_display_info()?;
        let before = self.uia.current_generation(session);
        let policy_ms = start.elapsed().as_millis();
        let attempt_started = Instant::now();

        let (operation, end) = match &request.intent {
            ComputerExecutionIntent::Semantic(action) => (Operation::Pattern(action.clone()), None),
            ComputerExecutionIntent::Pixel { action, .. } => {
                let point = |coordinate: &Coordinate| {
                    let (x, y, _) = self.background_coordinate(session, coordinate, &window)?;
                    if !in_window(target.bounds, x, y) {
                        return Err(ComputerError::InvalidCoordinate(
                            "Point outside background window".into(),
                        ));
                    }
                    Ok((x, y))
                };
                match action {
                    ComputerAction::MovePointer { to } => (Operation::Move, Some(point(to)?)),
                    ComputerAction::Click { at } => {
                        let at = point(at)?;
                        let click = self
                            .uia
                            .background_click(&display, session, &window, &target, at)?;
                        (Operation::Pattern(click), Some(at))
                    }
                    ComputerAction::Scroll {
                        at,
                        direction,
                        amount,
                    } => {
                        let at = point(at)?;
                        (Operation::Scroll(at, *direction, *amount), Some(at))
                    }
                    ComputerAction::Drag { from, to, .. } => {
                        let (from, to) = (point(from)?, point(to)?);
                        let slider = self
                            .uia
                            .background_drag(&display, session, &window, &target, from, to)?;
                        (Operation::Pattern(slider), Some(to))
                    }
                    _ => return Err(unavailable("Unsupported background pointer gesture")),
                }
            }
        };

        let mut verification_ms = 0;
        let mut generation_before = before;
        let mut element_id = None;
        let (method, mut outcome, mut verification) = match operation {
            Operation::Pattern(action) => {
                let result = self
                    .uia
                    .guarded_action(&display, session, &action, Some(&target))?;
                element_id = Some(result.element_id.clone());
                generation_before = result.observation_generation_before;
                verification_ms = millis_from_micros(result.timing.verification_micros);
                (
                    execution_method_for_semantic(&action),
                    execution_outcome_from_semantic(result.status),
                    execution_verification_from_semantic(&action, &result),
                )
            }
            Operation::Scroll(at, direction, amount) => {
                let (outcome, verification) = self.uia.background_scroll(
                    &display, session, &window, &target, at, direction, amount,
                )?;
                (ComputerExecutionMethod::PixelAction, outcome, verification)
            }
            Operation::Move => {
                target.check()?;
                (
                    ComputerExecutionMethod::PixelAction,
                    ComputerExecutionOutcome::Performed,
                    ComputerExecutionVerification {
                        detail: Some(
                            "Virtual cursor position only. No OS pointer or hover event.".into(),
                        ),
                        ..Default::default()
                    },
                )
            }
        };

        if outcome == ComputerExecutionOutcome::VerificationFailed || target.check().is_err() {
            // At this point a provider can already have acted. Never signal a
            // safe retry, including for an unverified Invoke.
            outcome = ComputerExecutionOutcome::OutcomeUnknown;
            verification = ComputerExecutionVerification {
                detail: Some("Background result uncertain. Observe before continuing.".into()),
                ..Default::default()
            };
        }
        if outcome == ComputerExecutionOutcome::OutcomeUnknown {
            self.uia.invalidate(session);
        } else if outcome == ComputerExecutionOutcome::Performed {
            if let Some(position) = end {
                self.uia.virtual_positions.insert(
                    session.clone(),
                    VirtualPointer {
                        window,
                        pid: target.pid,
                        bounds: core_rect(target.bounds),
                        position,
                    },
                );
            }
        }
        let generation_after = self.uia.current_generation(session);
        let elapsed = attempt_started.elapsed().as_millis();
        let mut timing = ComputerExecutionTiming {
            policy_ms,
            verification_ms,
            total_ms: start.elapsed().as_millis(),
            ..Default::default()
        };
        if element_id.is_some() {
            timing.semantic_attempt_ms = elapsed;
        } else {
            timing.pixel_attempt_ms = elapsed;
        }
        Ok(ComputerExecutionResult {
            requested_intent: request.intent.clone(),
            selected_strategy: request.strategy,
            attempts: vec![ComputerExecutionAttempt {
                method,
                outcome,
                semantic_element_id: element_id.clone(),
                pixel_target: None,
                verification: verification.clone(),
                generation_before,
                generation_after,
                timing_ms: elapsed,
                detail: verification.detail.clone(),
            }],
            final_outcome: outcome,
            semantic_element_id: element_id,
            pixel_target: None,
            verification,
            fallback_used: false,
            generation_before,
            generation_after,
            timing,
            explanation: format!("Windows background {method:?}: {outcome:?}"),
            security: Some(target.security),
        })
    }
}
