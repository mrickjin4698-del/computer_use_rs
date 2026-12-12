//! Bind a generation to actual AX objects. Window and child array indices
//! describe a particular enumeration, not the identity of its members.
use super::*;
use alice_computer_use_core::ComputerElement;

/// An owned, non-null AXUIElementRef. Only AX objects are accepted here.
/// A retained proxy can still become invalid when the remote control closes.
pub(super) struct AxElement(CFTypeRef);

// SAFETY: This is an immutable Core Foundation AX proxy, not a view or an
// observer tied to a run loop. Retaining/releasing it is thread-safe. Actions
// on cached proxies are serialized by the backend's exclusive mutable borrow.
unsafe impl Send for AxElement {}
unsafe impl Sync for AxElement {}

impl Clone for AxElement {
    fn clone(&self) -> Self {
        Self(unsafe { CFRetain(self.0) })
    }
}

impl Drop for AxElement {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

impl AxElement {
    fn from_owned(value: CFTypeRef) -> Result<Self, ComputerError> {
        if value.is_null() {
            return Err(ComputerError::TargetUnavailable("missing AX object".into()));
        }
        if unsafe { CFGetTypeID(value) != AXUIElementGetTypeID() } {
            unsafe { CFRelease(value) };
            return Err(ComputerError::TargetUnavailable("invalid AX object".into()));
        }
        Ok(Self(value))
    }

    pub(super) fn raw(&self) -> CFTypeRef {
        self.0
    }

    pub(super) fn same(&self, other: &Self) -> bool {
        unsafe { CFEqual(self.0, other.0) != 0 }
    }

    fn require_same(&self, current: &Self) -> Result<(), ComputerError> {
        if self.same(current) {
            Ok(())
        } else {
            Err(ComputerError::StaleElement(
                "the AX object at this target has been replaced".into(),
            ))
        }
    }

    pub(super) fn belongs_to(&self, window: &Self) -> Result<bool, ComputerError> {
        if self.same(window) {
            return Ok(true);
        }
        Ok(self
            .related("AXWindow")?
            .is_some_and(|owner| owner.same(window)))
    }

    pub(super) fn related(&self, attribute: &str) -> Result<Option<Self>, ComputerError> {
        ax_copy_attribute(self.0, attribute)?
            .map(Self::from_owned)
            .transpose()
    }

    pub(super) fn hit_test(
        target: &WindowRecord,
        point: CGPoint,
        expected: Option<&MacElementRecord>,
        isolated_press: bool,
    ) -> Result<Self, ComputerError> {
        let location = Point {
            x: point.x,
            y: point.y,
        };
        if !contains(target.bounds, location) {
            return Err(ComputerError::InvalidCoordinate(
                "coordinate is outside the target window".into(),
            ));
        }
        let application = Self::application(target.process_id)?;
        let window = window_for_application(&application, target)?;
        let mut element = std::ptr::null();
        // AXUIElement.h uses C float coordinates, unlike CGPoint's CGFloat.
        let result = unsafe {
            AXUIElementCopyElementAtPosition(
                application.0,
                point.x as f32,
                point.y as f32,
                &mut element,
            )
        };
        if result != AX_ERROR_SUCCESS {
            return Err(ax_error("AXUIElementCopyElementAtPosition", result));
        }
        let hit = Self::from_owned(element)?;
        // AXUIElementCopyElementAtPosition is scoped to a PID. A sibling
        // window can cover the requested point inside that same application.
        if !hit.belongs_to(&window)? {
            if isolated_press && expected.is_none() {
                // Never send AXPress to the occluder. Only resolve a unique,
                // enabled direct button of the window that supplied the image.
                let button = window.covered_button(location)?;
                window.require_same(&window_for_application(&application, target)?)?;
                return Ok(button);
            }
            return Err(ComputerError::TargetUnavailable(
                "AX hit test did not resolve to the requested window".into(),
            ));
        }
        if let Some(record) = expected {
            record.window.element.require_same(&window)?;
            record.element.require_same(&hit)?;
            if record.semantic.capabilities.editable && !ax_attribute_settable(hit.0, "AXValue") {
                return Err(ComputerError::StaleElement(
                    "AX control is no longer editable for pixel fallback".into(),
                ));
            }
            if !record.validate_properties()? {
                return Err(ComputerError::StaleElement(
                    "AX control is no longer enabled for pixel fallback".into(),
                ));
            }
        }
        Ok(hit)
    }

    fn covered_button(&self, point: Point) -> Result<Self, ComputerError> {
        let limits = SemanticObservationLimits {
            max_depth: 1,
            max_elements: 64,
        };
        let children = ax_children(self, limits, 0, 0)?.ok_or_else(ambiguous_hit)?;
        let button = unique_child_at(
            children.iter(),
            point,
            limits.max_elements as usize,
            |child| ax_rect_attribute(child.raw()),
        )?;
        if !button.belongs_to(self)?
            || ax_attribute_string(button.raw(), "AXRole").as_deref() != Some("AXButton")
            || ax_attribute_bool(button.raw(), "AXEnabled") != Some(true)
            || !ax_copy_action_names(button.raw())?.contains("AXPress")
        {
            return Err(ambiguous_hit());
        }
        Ok(button)
    }

    fn application(process_id: u32) -> Result<Self, ComputerError> {
        let application = unsafe { AXUIElementCreateApplication(process_id as i32) };
        if application.is_null() {
            return Err(ComputerError::AccessDenied(
                "AXUIElementCreateApplication returned null".into(),
            ));
        }
        Ok(Self(application))
    }
}

fn ambiguous_hit() -> ComputerError {
    ComputerError::TargetUnavailable(
        "cannot confirm a unique button under the covering window".into(),
    )
}

fn unique_child_at<T>(
    children: impl Iterator<Item = Result<T, ComputerError>>,
    point: Point,
    limit: usize,
    bounds: impl Fn(&T) -> Option<Rect>,
) -> Result<T, ComputerError> {
    let mut selected = None;
    for (index, child) in children.enumerate() {
        if index >= limit {
            return Err(ambiguous_hit());
        }
        let child = child?;
        if contains(bounds(&child).ok_or_else(ambiguous_hit)?, point)
            && selected.replace(child).is_some()
        {
            return Err(ambiguous_hit());
        }
    }
    selected.ok_or_else(ambiguous_hit)
}

pub(super) struct AxWindow {
    pub(super) id: WindowId,
    pub(super) element: AxElement,
}

impl MacElementRecord {
    pub(super) fn resolve(&self) -> Result<(WindowRecord, bool), ComputerError> {
        let target = observed_window(enumerate_window_records()?, &self.window.id)?;
        let window = find_ax_window(&target)?;
        self.window.element.require_same(&window)?;
        if !self.element.belongs_to(&window)? {
            return Err(ComputerError::StaleElement(
                "observed AX element or window is no longer attached".into(),
            ));
        }
        Ok((target, self.validate_properties()?))
    }

    // AX providers can recycle a control (e.g. a table row) without changing
    // its object identity. Reject a changed label, role or provider ID too.
    fn validate_properties(&self) -> Result<bool, ComputerError> {
        let element = self.element.raw();
        let read = |key: &str| {
            let Some(value) = ax_copy_attribute(element, key)? else {
                return Ok(None);
            };
            let text = ax_string_value(value);
            unsafe { CFRelease(value) };
            Ok::<_, ComputerError>(text)
        };
        let role = read("AXRole")?;
        let subrole = read("AXSubrole")?;
        let name = match read("AXTitle")?.filter(|title| !title.trim().is_empty()) {
            None => read("AXDescription")?,
            title => title,
        };
        validate_identity(
            &self.semantic,
            role.as_deref(),
            subrole.as_deref(),
            name.as_deref(),
            read("AXIdentifier")?.as_deref(),
        )?;
        let Some(enabled) = ax_copy_attribute(element, "AXEnabled")? else {
            return Ok(true);
        };
        let result = ax_bool_value(enabled);
        unsafe { CFRelease(enabled) };
        Ok(result == Some(true))
    }
}

fn validate_identity(
    expected: &ComputerElement,
    role: Option<&str>,
    subrole: Option<&str>,
    name: Option<&str>,
    identifier: Option<&str>,
) -> Result<(), ComputerError> {
    if role != Some(expected.role.as_str())
        || subrole.or(role) != Some(expected.control_type.as_str())
        || name != expected.name.as_deref()
        || identifier != expected.automation_id.as_deref()
    {
        return Err(ComputerError::StaleElement(
            "AX control identity changed since observation".into(),
        ));
    }
    Ok(())
}

/// Keep the array alive during iteration. Retain only visited children, even
/// when an earlier subtree consumes the remaining element budget.
pub(super) struct AxArray(CFArrayRef);

impl Drop for AxArray {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

impl AxArray {
    fn new(array: CFArrayRef) -> Result<Self, ComputerError> {
        let result = Self(array);
        if unsafe { CFGetTypeID(array) != CFArrayGetTypeID() } {
            return Err(ComputerError::TargetUnavailable("invalid AX array".into()));
        }
        Ok(result)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = Result<AxElement, ComputerError>> + '_ {
        (0..unsafe { CFArrayGetCount(self.0) }).map(|index| {
            let value = unsafe { CFArrayGetValueAtIndex(self.0, index) };
            if value.is_null() {
                return Err(ComputerError::TargetUnavailable("empty AX entry".into()));
            }
            AxElement::from_owned(unsafe { CFRetain(value) })
        })
    }
}

fn child_read_limit(limits: SemanticObservationLimits, depth: u32, visited: usize) -> CFIndex {
    // One extra entry distinguishes an exact fit from a truncated subtree.
    if depth >= limits.max_depth {
        1
    } else {
        (limits.max_elements as usize).saturating_sub(visited) as CFIndex + 1
    }
}

pub(super) fn ax_children(
    element: &AxElement,
    limits: SemanticObservationLimits,
    depth: u32,
    visited: usize,
) -> Result<Option<AxArray>, ComputerError> {
    let attribute = ax_attribute("AXChildren")?;
    let mut values = std::ptr::null();
    let result = unsafe {
        AXUIElementCopyAttributeValues(
            element.0,
            attribute,
            0,
            child_read_limit(limits, depth, visited),
            &mut values,
        )
    };
    unsafe { CFRelease(attribute) };
    match result {
        AX_ERROR_SUCCESS if !values.is_null() => AxArray::new(values).map(Some),
        AX_ERROR_SUCCESS | AX_ERROR_ATTRIBUTE_UNSUPPORTED | AX_ERROR_NO_VALUE => Ok(None),
        error => Err(ax_error(
            "AXUIElementCopyAttributeValues(AXChildren)",
            error,
        )),
    }
}

const WINDOW_TOLERANCE: f64 = 2.0;

fn observed_window(
    windows: Vec<WindowRecord>,
    id: &WindowId,
) -> Result<WindowRecord, ComputerError> {
    if !windows.iter().any(|record| &record.id == id) {
        return Err(ComputerError::StaleElement(
            "the observed window is no longer present".into(),
        ));
    }
    ax_target_record(windows, id)
}

pub(super) fn ax_target_record(
    windows: Vec<WindowRecord>,
    id: &WindowId,
) -> Result<WindowRecord, ComputerError> {
    let target = windows
        .iter()
        .find(|record| &record.id == id)
        .ok_or_else(|| ComputerError::TargetUnavailable(format!("window {id} is gone")))?;
    // Even a unique AX candidate is unsafe when two CG windows are
    // indistinguishable and one of them isn't exposed via Accessibility.
    if windows.iter().any(|other| {
        other.process_id == target.process_id
            && other.id != target.id
            && (target.title.is_empty() || other.title.is_empty() || other.title == target.title)
            && rect_close(other.bounds, target.bounds, WINDOW_TOLERANCE)
    }) {
        return Err(ComputerError::TargetUnavailable(
            "multiple CoreGraphics windows match the requested AX target".into(),
        ));
    }
    Ok(target.clone())
}

pub(super) fn find_ax_window(target: &WindowRecord) -> Result<AxElement, ComputerError> {
    let application = AxElement::application(target.process_id)?;
    window_for_application(&application, target)
}

fn window_for_application(
    application: &AxElement,
    target: &WindowRecord,
) -> Result<AxElement, ComputerError> {
    let array = ax_copy_attribute(application.0, "AXWindows")?.ok_or_else(|| {
        ComputerError::TargetUnavailable("application did not expose AXWindows".into())
    })?;
    let windows = AxArray::new(array)?;
    let window = unique_ax_window(
        target,
        windows.iter(),
        |window| ax_rect_attribute(window.0),
        |window| ax_attribute_string(window.0, "AXTitle"),
    )?;
    let mut pid = 0;
    let status = unsafe { AXUIElementGetPid(window.0, &mut pid) };
    if status != AX_ERROR_SUCCESS || pid != target.process_id as i32 {
        return Err(ComputerError::TargetUnavailable(
            "AX window owner does not match the selected process".into(),
        ));
    }
    Ok(window)
}

fn unique_ax_window<T>(
    target: &WindowRecord,
    windows: impl Iterator<Item = Result<T, ComputerError>>,
    bounds: impl Fn(&T) -> Option<Rect>,
    title: impl Fn(&T) -> Option<String>,
) -> Result<T, ComputerError> {
    let mut selected = None;
    for window in windows {
        let window = window?;
        if !bounds(&window).is_some_and(|rect| rect_close(rect, target.bounds, WINDOW_TOLERANCE)) {
            continue;
        }
        // A title alone cannot bind a CG window number. With title redaction,
        // geometry must be unique across both the CG and AX window lists.
        if !target.title.is_empty() && title(&window).as_deref() != Some(&target.title) {
            continue;
        }
        if selected.is_some() {
            return Err(ComputerError::TargetUnavailable(
                "multiple AX windows match the requested CoreGraphics window".into(),
            ));
        }
        selected = Some(window);
    }
    selected.ok_or_else(|| {
        ComputerError::TargetUnavailable(
            "AXWindows did not contain the selected CoreGraphics window".into(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(id: &str, title: &str, x: f64) -> WindowRecord {
        WindowRecord {
            id: WindowId::new(id),
            process_id: 42,
            title: title.to_owned(),
            owner_name: "test".into(),
            active: false,
            bounds: Rect {
                origin: Point { x, y: 20.0 },
                size: Size {
                    width: 300.0,
                    height: 200.0,
                },
            },
        }
    }

    fn select(
        target: &WindowRecord,
        candidates: &[WindowRecord],
    ) -> Result<WindowId, ComputerError> {
        unique_ax_window(
            target,
            candidates.iter().map(Ok),
            |candidate| Some(candidate.bounds),
            |candidate| Some(candidate.title.clone()),
        )
        .map(|window| window.id.clone())
    }

    fn assert_refused(error: ComputerError) {
        assert!(!can_take_over(
            ComputerExecutionMode::BackgroundPreferred,
            &error
        ));
        assert!(matches!(
            execution_outcome_from_error(&error),
            ComputerExecutionOutcome::StaleElement | ComputerExecutionOutcome::TargetUnavailable
        ));
    }

    #[test]
    fn hit_test_uses_sdk_float_coordinates() {
        // Compile-time ABI regression check. No request is sent to the desktop.
        let _: unsafe extern "C" fn(CFTypeRef, f32, f32, *mut CFTypeRef) -> i32 =
            AXUIElementCopyElementAtPosition;
    }

    #[test]
    fn retained_ax_object_is_compared_by_identity_across_lookups() {
        // Construct proxies only. No AX property queries, actions or prompts.
        let original = AxElement::application(std::process::id()).unwrap();
        let retained = original.clone();
        drop(original);
        let same = AxElement::application(std::process::id()).unwrap();
        let different = AxElement::from_owned(unsafe { AXUIElementCreateSystemWide() }).unwrap();
        retained.require_same(&same).unwrap();
        assert_refused(retained.require_same(&different).unwrap_err());
    }

    #[test]
    fn covered_button_requires_one_complete_unambiguous_hit() {
        let point = Point { x: 2.0, y: 5.0 };
        let pick = |xs: &[f64]| {
            unique_child_at(xs.iter().copied().map(Ok), point, 2, |&x| {
                x.is_finite().then_some(Rect {
                    origin: Point { x, y: 0.0 },
                    size: Size {
                        width: 10.0,
                        height: 10.0,
                    },
                })
            })
        };
        assert_eq!(pick(&[20.0, 0.0]).unwrap(), 0.0);
        assert!(pick(&[0.0, 1.0]).is_err());
        assert!(pick(&[0.0, f64::NAN]).is_err());
        assert!(pick(&[20.0]).is_err());
        assert!(pick(&[0.0, 20.0, 40.0]).is_err());
    }

    #[test]
    fn window_order_does_not_redirect_a_same_title_target() {
        let target = window("requested", "Document", -500.0);
        let wrong = window("other", "Document", 0.0);
        let right = window("match", "Document", -499.0);
        let mut candidates = [wrong, right.clone()];
        assert_eq!(select(&target, &candidates).unwrap(), right.id);
        candidates.reverse();
        assert_eq!(select(&target, &candidates).unwrap(), right.id);
        // The requested window closed after the CG listing. Never reuse a
        // remaining window simply because its title is the same.
        assert_refused(select(&target, &candidates[1..]).unwrap_err());
    }

    #[test]
    fn duplicate_and_inconsistent_ax_matches_are_refused() {
        let target = window("requested", "A", 0.0);
        let candidates = [window("A", "A", 0.0), window("B", "B", 0.0)];
        assert_eq!(select(&target, &candidates).unwrap(), candidates[0].id);
        assert_refused(select(&target, &candidates[1..]).unwrap_err());
        assert_refused(select(&window("redacted", "", 0.0), &candidates).unwrap_err());
        assert_refused(select(&target, &[target.clone(), candidates[0].clone()]).unwrap_err());
    }

    #[test]
    fn hidden_cg_sibling_cannot_be_mistaken_for_a_unique_ax_match() {
        let target = window("requested", "", 5.0);
        let mut sibling = window("overlay", "", 5.0);
        let result = ax_target_record(vec![target.clone(), sibling.clone()], &target.id);
        assert_refused(result.err().unwrap());
        assert_refused(
            ax_target_record(vec![sibling.clone()], &target.id)
                .err()
                .unwrap(),
        );
        sibling.process_id += 1;
        assert!(ax_target_record(vec![target.clone(), sibling], &target.id).is_ok());
    }

    #[test]
    fn closed_observed_window_is_stale_but_ambiguity_is_unavailable() {
        let target = window("requested", "", 5.0);
        let sibling = window("overlay", "", 5.0);
        assert!(matches!(
            observed_window(vec![sibling.clone()], &target.id),
            Err(ComputerError::StaleElement(_))
        ));
        assert!(matches!(
            observed_window(vec![target.clone(), sibling], &target.id),
            Err(ComputerError::TargetUnavailable(_))
        ));
        assert!(matches!(
            ax_error("AXWindow", -25202),
            ComputerError::StaleElement(_)
        ));
        assert!(!semantic_status_allows_pixel_fallback(
            SemanticActionStatus::ElementUnavailable
        ));
    }

    #[test]
    fn recycled_controls_cannot_admit_actions_or_pixel_fallback() {
        let expected = ComputerElement {
            id: ElementId::new("ax-test"),
            parent_id: None,
            child_ids: Vec::new(),
            role: "AXTextField".into(),
            control_type: "AXTextField".into(),
            name: Some("City".into()),
            automation_id: Some("city".into()),
            class_name: None,
            value_summary: None,
            text_summary: None,
            bounds: None,
            enabled: true,
            focused: false,
            focusable: true,
            offscreen: false,
            toggle_state: None,
            selected: None,
            expanded: None,
            range_value: None,
            range_minimum: None,
            range_maximum: None,
            capabilities: Default::default(),
        };
        let role = Some("AXTextField");
        let name = Some("City");
        let identifier = Some("city");
        assert!(validate_identity(&expected, role, None, name, identifier).is_ok());
        for (role, subrole, name, identifier) in [
            (None, None, name, identifier),
            (Some("AXButton"), None, name, identifier),
            (role, Some("AXSecureTextField"), name, identifier),
            (role, None, Some("Address"), identifier),
            (role, None, name, Some("other")),
            (role, None, name, None),
        ] {
            assert_refused(
                validate_identity(&expected, role, subrole, name, identifier).unwrap_err(),
            );
        }
        assert!(!semantic_status_allows_pixel_fallback(
            SemanticActionStatus::StaleElement
        ));
    }

    #[test]
    fn children_are_bounded_even_at_depth_or_element_limit() {
        let limits = SemanticObservationLimits {
            max_depth: 2,
            max_elements: 5,
        };
        assert_eq!(child_read_limit(limits, 0, 1), 5);
        assert_eq!(child_read_limit(limits, 1, 4), 2);
        assert_eq!(child_read_limit(limits, 1, 5), 1);
        assert_eq!(child_read_limit(limits, 2, 2), 1);
    }
}
