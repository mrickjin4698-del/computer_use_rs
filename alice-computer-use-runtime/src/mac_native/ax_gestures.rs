//! Scoped AX gestures. A drag applies a single range change without mouse events.
use super::*;

pub(super) fn show_menu(hit: &AxElement) -> Result<(), ComputerError> {
    let element = hit.raw();
    if !ax_copy_action_names(element)?.contains("AXShowMenu") {
        return Err(ComputerError::Unsupported {
            capability: "background_ax_show_menu".into(),
            detail: "the hit control does not advertise AXShowMenu".into(),
        });
    }
    require_enabled(element)?;
    // AX can acknowledge this call without exposing the resulting menu.
    // Report dispatch only, never a verified menu or an AXPress substitute.
    ax_perform_action(element, "AXShowMenu")
}

fn require_enabled(element: CFTypeRef) -> Result<(), ComputerError> {
    if ax_attribute_bool(element, "AXEnabled") != Some(true) {
        return Err(ComputerError::TargetUnavailable(
            "cannot confirm that the hit control is enabled".into(),
        ));
    }
    Ok(())
}

fn unsupported_drag() -> ComputerError {
    ComputerError::Unsupported {
        capability: "background_ax_range_drag".into(),
        detail:
            "background drag requires one writable AXSlider or an AXScrollBar thumb and page track"
                .into(),
    }
}

// AppKit hits the thumb (AXValueIndicator) or the page-sized regions on
// either side of the thumb (AXButton). Never invoke these buttons or walk
// beyond their immediate owner in the already checked window.
enum DragPart {
    Slider,
    Thumb,
    Page { increment: bool },
}

fn drag_owner(hit: &AxElement) -> Result<(AxElement, DragPart), ComputerError> {
    let part = match ax_attribute_string(hit.raw(), "AXRole").as_deref() {
        Some("AXSlider") => return Ok((hit.clone(), DragPart::Slider)),
        Some("AXValueIndicator") => DragPart::Thumb,
        Some("AXButton") => match ax_attribute_string(hit.raw(), "AXSubrole").as_deref() {
            Some("AXIncrementPage") => DragPart::Page { increment: true },
            Some("AXDecrementPage") => DragPart::Page { increment: false },
            _ => return Err(unsupported_drag()),
        },
        _ => return Err(unsupported_drag()),
    };
    let parent = hit.related("AXParent")?.ok_or_else(unsupported_drag)?;
    let window = hit.related("AXWindow")?.ok_or_else(unsupported_drag)?;
    if !parent.belongs_to(&window)? {
        return Err(ComputerError::StaleElement(
            "AX drag owner changed windows".into(),
        ));
    }
    Ok((parent, part))
}

impl MacNativeBackend {
    pub(super) fn background_range_drag(
        &mut self,
        session: &ComputerSessionId,
        target: &WindowRecord,
        from: &Coordinate,
        to: &Coordinate,
    ) -> Result<ComputerExecutionVerification, ComputerError> {
        let (start, _) = self.background_coordinate(session, from, target)?;
        let (end, detail) = self.virtual_cursor_move(session, to, target)?;
        let hit = self.background_element_at(target, start, None)?;
        let destination = self.background_element_at(target, end, None)?;
        let (owner, source) = drag_owner(&hit)?;
        let (other, release) = drag_owner(&destination)?;
        let element = owner.raw();
        if !owner.same(&other) || !ax_attribute_settable(element, "AXValue") {
            return Err(unsupported_drag());
        }
        let vertical = match ax_attribute_string(element, "AXOrientation").as_deref() {
            Some("AXHorizontalOrientation") => false,
            Some("AXVerticalOrientation") => true,
            _ => return Err(unsupported_drag()),
        };
        require_enabled(element)?;
        let bounds = ax_rect_attribute(element).ok_or_else(unsupported_drag)?;
        let current = ax_attribute_number(element, "AXValue").ok_or_else(unsupported_drag)?;
        let (route, requested) = match (
            ax_attribute_string(element, "AXRole").as_deref(),
            source,
            release,
        ) {
            (
                Some("AXSlider"),
                DragPart::Slider | DragPart::Thumb,
                DragPart::Slider | DragPart::Thumb,
            ) => {
                let minimum =
                    ax_attribute_number(element, "AXMinValue").ok_or_else(unsupported_drag)?;
                let maximum =
                    ax_attribute_number(element, "AXMaxValue").ok_or_else(unsupported_drag)?;
                let value = slider_target(bounds, start, end, vertical, minimum, maximum, current)?;
                ("background_ax_slider_drag", value)
            }
            (Some("AXScrollBar"), DragPart::Thumb, DragPart::Page { increment }) => {
                // AppKit omits both bounds. Never apply normalized deltas
                // to a provider advertising a different scale.
                let minimum = ax_attribute_number(element, "AXMinValue");
                let maximum = ax_attribute_number(element, "AXMaxValue");
                if !matches!((minimum, maximum), (None, None) | (Some(0.0), Some(1.0))) {
                    return Err(unsupported_drag());
                }
                let thumb = ax_rect_attribute(hit.raw()).ok_or_else(unsupported_drag)?;
                let page = ax_rect_attribute(destination.raw()).ok_or_else(unsupported_drag)?;
                if !inside(bounds, start)
                    || !inside(bounds, end)
                    || !inside(thumb, start)
                    || !inside(page, end)
                    || ax_attribute_number(hit.raw(), "AXValue") != Some(current)
                {
                    return Err(ComputerError::StaleElement(
                        "scroll thumb or track moved".into(),
                    ));
                }
                let (delta, available) = if vertical {
                    (end.y - start.y, page.size.height)
                } else {
                    (end.x - start.x, page.size.width)
                };
                let value = scrollbar_target(current, delta, available, increment)?;
                ("background_ax_scrollbar_drag", value)
            }
            (Some("AXScrollBar"), DragPart::Page { .. }, _) => {
                return Err(ComputerError::StaleElement(
                    "drag must start on the current scroll thumb".into(),
                ));
            }
            _ => return Err(unsupported_drag()),
        };

        let value = ax_number(requested)?;
        let result = ax_set_attribute(element, "AXValue", value);
        unsafe { CFRelease(value) };
        result?;
        let actual = confirm_change(current, requested, ax_attribute_number(element, "AXValue"))?;
        Ok(ComputerExecutionVerification {
            kind: Some(ComputerExecutionVerificationKind::ValueEquals),
            verified: true,
            state_changed: Some(true),
            range_value: Some(actual),
            detail: Some(format!("backend=mac-native; route={route}; {detail}")),
            ..Default::default()
        })
    }
}

fn inside(bounds: Rect, p: CGPoint) -> bool {
    contains(bounds, Point { x: p.x, y: p.y })
}

// NSScroller exposes a normalized AXValue without AXMinValue/AXMaxValue.
// The page length is the thumb's remaining travel, excluding the knob and
// track insets. The subrole must agree with the direction of the gesture.
fn scrollbar_target(
    current: f64,
    delta: f64,
    available: f64,
    increment: bool,
) -> Result<f64, ComputerError> {
    if !(0.0..=1.0).contains(&current)
        || !delta.is_finite()
        || delta == 0.0
        || !available.is_finite()
        || available <= 0.0
        || (delta > 0.0) != increment
    {
        return Err(unsupported_drag());
    }
    let edge = if increment { 1.0 } else { 0.0 };
    let value = current + (edge - current) * (delta.abs() / available).min(1.0);
    if value == current {
        return Err(unsupported_drag());
    }
    Ok(value)
}

// Map the release point linearly over the AX bounds. Validate the start
// against the current thumb first. One thumb radius accounts for track inset.
fn slider_target(
    bounds: Rect,
    from: CGPoint,
    to: CGPoint,
    vertical: bool,
    minimum: f64,
    maximum: f64,
    current: f64,
) -> Result<f64, ComputerError> {
    // AX screen coordinates increase downward. NSSlider increases upward.
    let (span, thickness, start, end) = if vertical {
        let bottom = bounds.origin.y + bounds.size.height;
        (
            bounds.size.height,
            bounds.size.width,
            bottom - from.y,
            bottom - to.y,
        )
    } else {
        (
            bounds.size.width,
            bounds.size.height,
            from.x - bounds.origin.x,
            to.x - bounds.origin.x,
        )
    };
    let range = maximum - minimum;
    if !range.is_finite()
        || range <= 0.0
        || !(minimum..=maximum).contains(&current)
        || span <= thickness
        || start == end
        || !inside(bounds, from)
        || !inside(bounds, to)
    {
        return Err(unsupported_drag());
    }
    let thumb = span * ((current - minimum) / range);
    if (start - thumb).abs() > thickness / 2.0 {
        return Err(ComputerError::StaleElement(
            "drag start does not match the current slider thumb".into(),
        ));
    }
    let requested = minimum + (end / span) * range;
    if !requested.is_finite() || requested == current {
        return Err(unsupported_drag());
    }
    Ok(requested)
}

fn confirm_change(current: f64, requested: f64, actual: Option<f64>) -> Result<f64, ComputerError> {
    // Limit tolerance by the requested displacement, not the absolute
    // value. A large offset must not mask a partial move on a narrow range.
    let tolerance = (requested - current).abs() * 1e-6;
    actual
        .filter(|&actual| actual != current && (actual - requested).abs() <= tolerance)
        .ok_or_else(|| {
            ComputerError::Backend(
                "OUTCOME_UNKNOWN: AXValue write did not confirm the requested range change".into(),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track() -> Rect {
        Rect {
            origin: Point { x: -200.0, y: 10.0 },
            size: Size {
                width: 200.0,
                height: 20.0,
            },
        }
    }

    fn point(x: f64) -> CGPoint {
        CGPoint { x, y: 20.0 }
    }

    #[test]
    fn only_simple_left_drag_and_right_click_are_candidates() {
        let at = Coordinate {
            point: Point { x: 12.0, y: 23.0 },
            space: CoordinateSpace::DesktopPhysical,
            extent: track().size,
            dpi: DpiScale::ONE,
            display_id: None,
            frame_id: None,
        };
        assert!(ComputerAction::RightClick { at: at.clone() }.is_background_candidate());
        for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
            let drag = ComputerAction::Drag {
                from: at.clone(),
                to: at.clone(),
                button,
            };
            assert_eq!(drag.is_background_candidate(), button == MouseButton::Left);
        }
        let drag = ComputerAction::ModifiedPointer {
            action: ComputerPointerAction::Drag {
                path: vec![at.clone(), at.clone(), at],
                button: MouseButton::Left,
            },
            modifiers: vec![],
        };
        assert!(!drag.is_background_candidate());
    }

    #[test]
    fn slider_target_checks_both_points_range_and_thumb() {
        let compute = |x, y, min, max, current| {
            slider_target(track(), point(x), point(y), false, min, max, current)
        };
        assert_eq!(compute(-152.0, -50.0, -10.0, 30.0, 0.0).unwrap(), 20.0);
        assert_eq!(compute(-50.0, -150.0, -10.0, 30.0, 20.0).unwrap(), 0.0);
        for error in [
            compute(-201.0, -50.0, 0.0, 1.0, 0.0),
            compute(-100.0, 0.0, 0.0, 1.0, 0.5),
            compute(-100.0, -100.0, 0.0, 1.0, 0.5),
            compute(-100.0, -50.0, 0.0, 0.0, 0.0),
            compute(-100.0, -50.0, 0.0, f64::INFINITY, 0.0),
            compute(-100.0, -50.0, 0.0, 1.0, f64::NAN),
        ] {
            assert!(unsupported_route(&error.unwrap_err()));
        }
        let stale = compute(-50.0, -150.0, 0.0, 1.0, 0.5).unwrap_err();
        assert!(!can_take_over(
            ComputerExecutionMode::BackgroundPreferred,
            &stale
        ));
    }

    #[test]
    fn vertical_slider_counts_up_from_the_bottom() {
        let bounds = Rect {
            origin: Point { x: 10.0, y: -200.0 },
            size: Size {
                width: 20.0,
                height: 200.0,
            },
        };
        let point = |y| CGPoint { x: 20.0, y };
        let value = |start, end, current| {
            slider_target(bounds, point(start), point(end), true, 0.0, 100.0, current)
        };
        assert_eq!(value(-50.0, -150.0, 25.0).unwrap(), 75.0);
        assert_eq!(value(-150.0, -50.0, 75.0).unwrap(), 25.0);
        assert!(matches!(
            value(-50.0, -150.0, 75.0),
            Err(ComputerError::StaleElement(_))
        ));
        assert!(value(-50.0, 0.0, 25.0).is_err());
    }

    #[test]
    fn scrollbar_uses_page_travel_and_refuses_contradictory_directions() {
        assert_eq!(scrollbar_target(0.25, 80.0, 120.0, true).unwrap(), 0.75);
        assert_eq!(scrollbar_target(0.75, -80.0, 120.0, false).unwrap(), 0.25);
        assert_eq!(scrollbar_target(0.75, 51.0, 50.0, true).unwrap(), 1.0);
        assert_eq!(scrollbar_target(0.25, -51.0, 50.0, false).unwrap(), 0.0);
        for error in [
            scrollbar_target(0.25, 80.0, 120.0, false),
            scrollbar_target(0.25, -80.0, 120.0, true),
            scrollbar_target(0.25, 80.0, 0.0, true),
            scrollbar_target(0.25, 0.0, 120.0, true),
            scrollbar_target(25.0, 80.0, 120.0, true),
            scrollbar_target(1.0, 80.0, 120.0, true),
        ] {
            assert!(unsupported_route(&error.unwrap_err()));
        }
    }

    #[test]
    fn unconfirmed_slider_write_cannot_trigger_mouse_replay() {
        assert_eq!(confirm_change(10.0, 50.0, Some(50.0)).unwrap(), 50.0);
        assert!(confirm_change(1e10, 1e10 + 1.0, Some(1e10 + 0.1)).is_err());
        for value in [None, Some(10.0), Some(49.0), Some(f64::NAN)] {
            let error = confirm_change(10.0, 50.0, value).unwrap_err();
            assert_eq!(
                execution_outcome_from_error(&error),
                ComputerExecutionOutcome::OutcomeUnknown
            );
            assert!(!can_take_over(
                ComputerExecutionMode::BackgroundPreferred,
                &error
            ));
        }
    }
}
