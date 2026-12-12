//! A background hit is a point in the UIA subtree of the bound HWND.
//! ElementFromPoint would resolve a covering window in another application.

use super::spatial::{click_action, drag_action, hit_path, scroll_percent, unavailable, Position};
use super::*;
use alice_computer_use_core::{
    ComputerExecutionOutcome, ComputerExecutionVerification, ComputerExecutionVerificationKind,
    ScrollDirection,
};
use windows::Win32::UI::{
    Accessibility::UIA_ScrollPatternNoScroll,
    WindowsAndMessaging::{GetAncestor, GA_ROOT},
};

fn stale() -> ComputerError {
    ComputerError::StaleElement("UI Automation target changed before background dispatch".into())
}

/// Called after resolving the original RuntimeId and acquiring its pattern,
/// immediately before the first (and only) mutating COM method.
pub(super) fn check_element(
    target: &BackgroundTarget,
    element: &IUIAutomationElement,
    record: &UiaElementRecord,
    display: &NativeDisplayInfo,
    allow_offscreen: bool,
) -> Result<(), ComputerError> {
    let expected = &record.semantic;
    if target.hwnd.0 as isize != record.hwnd
        || record.pid != target.pid
        || record.password
        || !expected.enabled
        || (expected.offscreen && !allow_offscreen)
    {
        return Err(unavailable(
            "Inactive UIA target cannot be verified as accessible",
        ));
    }
    unsafe {
        if element.CurrentProcessId().ok().map(|pid| pid as u32) != Some(target.pid)
            || !element.CurrentIsEnabled().is_ok_and(|v| v.as_bool())
            || !element.CurrentIsPassword().is_ok_and(|v| !v.as_bool())
            || (!allow_offscreen && !element.CurrentIsOffscreen().is_ok_and(|v| !v.as_bool()))
            || !runtime_id(element).is_ok_and(|id| !id.is_empty() && id == record.runtime_id)
        {
            return Err(stale());
        }
        let native = element.CurrentNativeWindowHandle().map_err(|_| stale())?;
        if !native.is_invalid() && GetAncestor(native, GA_ROOT) != target.hwnd {
            return Err(stale());
        }
        let control_type = element.CurrentControlType().map_err(|_| stale())?;
        let bounds = element
            .CurrentBoundingRectangle()
            .ok()
            .and_then(|rect| coordinate_from_rect(rect, display));
        if control_type_name(control_type.0) != expected.control_type
            || read_bstr(|| element.CurrentName(), MAX_PROPERTY_TEXT_UTF16) != expected.name
            || read_bstr(|| element.CurrentClassName(), MAX_PROPERTY_TEXT_UTF16)
                != expected.class_name
            || read_bstr(|| element.CurrentAutomationId(), MAX_PROPERTY_TEXT_UTF16)
                != expected.automation_id
            || bounds != expected.bounds
        {
            return Err(stale());
        }
    }
    target.check()
}

impl UiaStore {
    fn spatial_tree(
        &mut self,
        display: &NativeDisplayInfo,
        session: &ComputerSessionId,
        window: &WindowId,
        target: &BackgroundTarget,
    ) -> Result<SemanticObservation, ComputerError> {
        target.check()?;
        let tree = self.observe(
            display,
            target.hwnd,
            session,
            window,
            SemanticObservationLimits::default(),
        )?;
        if tree.metadata.truncated {
            return Err(unavailable(
                "Incomplete UIA hit test. Choose a semantic element",
            ));
        }
        target.check()?;
        Ok(tree)
    }

    pub(in super::super) fn background_click(
        &mut self,
        display: &NativeDisplayInfo,
        session: &ComputerSessionId,
        window: &WindowId,
        target: &BackgroundTarget,
        at: Position,
    ) -> Result<SemanticAction, ComputerError> {
        let tree = self.spatial_tree(display, session, window, target)?;
        let path = hit_path(&tree.elements, at)?;
        click_action(path.last().ok_or_else(stale)?)
    }

    pub(in super::super) fn background_drag(
        &mut self,
        display: &NativeDisplayInfo,
        session: &ComputerSessionId,
        window: &WindowId,
        target: &BackgroundTarget,
        from: Position,
        to: Position,
    ) -> Result<SemanticAction, ComputerError> {
        let tree = self.spatial_tree(display, session, window, target)?;
        drag_action(&tree.elements, from, to)
    }

    #[allow(clippy::too_many_arguments)]
    pub(in super::super) fn background_scroll(
        &mut self,
        display: &NativeDisplayInfo,
        session: &ComputerSessionId,
        window: &WindowId,
        target: &BackgroundTarget,
        at: Position,
        direction: ScrollDirection,
        amount: u32,
    ) -> Result<(ComputerExecutionOutcome, ComputerExecutionVerification), ComputerError> {
        let tree = self.spatial_tree(display, session, window, target)?;
        let path = hit_path(&tree.elements, at)?;
        let _apartment = Apartment::enter()?;
        let automation: IUIAutomation = unsafe {
            CoCreateInstance(&CLSID_CUI_AUTOMATION, None, CLSCTX_INPROC_SERVER)
                .map_err(|error| uia_action_error("CoCreateInstance(CUIAutomation)", error))?
        };
        let horizontal = matches!(direction, ScrollDirection::Left | ScrollDirection::Right);
        let backwards = matches!(direction, ScrollDirection::Left | ScrollDirection::Up);
        let delta = if backwards {
            -f64::from(amount)
        } else {
            f64::from(amount)
        };
        for hit in path.into_iter().rev().filter(|h| h.capabilities.scrollable) {
            let record = self
                .sessions
                .get(session)
                .and_then(|s| s.current.get(&hit.id))
                .ok_or_else(stale)?;
            let element =
                unsafe { resolve_runtime_element(&automation, target.hwnd, &record.runtime_id)? };
            let pattern = unsafe {
                element.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)
            };
            // ScrollItemPattern alone marks the child as scrollable in the
            // public tree. Its parent owns the viewport.
            let Ok(pattern) = pattern else {
                if hit.capabilities.scroll_into_view {
                    continue;
                }
                return Err(stale());
            };
            let bounds = hit.bounds.as_ref().ok_or_else(stale)?;
            let read = || unsafe {
                if horizontal {
                    pattern.CurrentHorizontalScrollPercent()
                } else {
                    pattern.CurrentVerticalScrollPercent()
                }
            };
            let current = read().map_err(|_| stale())?;
            let (view, extent) = unsafe {
                if horizontal {
                    (pattern.CurrentHorizontalViewSize(), bounds.extent.width)
                } else {
                    (pattern.CurrentVerticalViewSize(), bounds.extent.height)
                }
            };
            let next = scroll_percent(current, view.map_err(|_| stale())?, extent, delta)?;
            check_element(target, &element, record, display, false)?;
            let sent = unsafe {
                if horizontal {
                    pattern.SetScrollPercent(next, UIA_ScrollPatternNoScroll)
                } else {
                    pattern.SetScrollPercent(UIA_ScrollPatternNoScroll, next)
                }
            };
            let verified = sent.is_ok()
                && read().is_ok_and(|after| {
                    (0.0..=100.0).contains(&after) && (after - current) * delta > 0.0
                });
            self.invalidate(session);
            return Ok((
                if verified {
                    ComputerExecutionOutcome::Performed
                } else {
                    ComputerExecutionOutcome::OutcomeUnknown
                },
                ComputerExecutionVerification {
                    kind: Some(ComputerExecutionVerificationKind::SemanticStateChanged),
                    verified,
                    state_changed: verified.then_some(true),
                    detail: Some(
                        if verified {
                            "UIA scroll advanced in the requested direction"
                        } else {
                            "UIA scroll dispatched once without confirmed movement"
                        }
                        .into(),
                    ),
                    ..Default::default()
                },
            ));
        }
        Err(unavailable("No UIA scroll viewport at background point"))
    }
}
