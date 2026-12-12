//! Platform-neutral decisions for the Windows UIA control view.
//! Keep coordinate and ambiguity rules testable without a Windows desktop.
use alice_computer_use_core::{
    ComputerElement, ComputerError, Coordinate, CoordinateSpace, Rect, SemanticAction, WindowId,
};

pub(crate) type Position = (i32, i32);

/// The marker is rendered only on a later image of the same process,
/// window and physical rectangle. It does not synthesize a hover event.
pub(crate) struct VirtualPointer {
    pub(crate) window: WindowId,
    pub(crate) pid: u32,
    pub(crate) bounds: Rect,
    pub(crate) position: Position,
}

impl VirtualPointer {
    pub(crate) fn draw(&self, target: (&WindowId, u32), frame: Rect, pixels: &mut [u8]) {
        if target != (&self.window, self.pid) || self.bounds != frame {
            return;
        }
        let cx = i64::from(self.position.0) - frame.origin.x as i64;
        let cy = i64::from(self.position.1) - frame.origin.y as i64;
        let width = frame.size.width as i64;
        let height = frame.size.height as i64;
        for y in (cy - 9).max(0)..=(cy + 9).min(height - 1) {
            for x in (cx - 9).max(0)..=(cx + 9).min(width - 1) {
                let distance = (x - cx).pow(2) + (y - cy).pow(2);
                let bgra = match distance {
                    0..=4 | 36..=49 => [25, 80, 255, 255],
                    50..=64 => [255; 4],
                    65..=81 => [0, 0, 0, 255],
                    _ => continue,
                };
                let offset = ((y * width + x) * 4) as usize;
                pixels[offset..offset + 4].copy_from_slice(&bgra);
            }
        }
    }
}

pub(crate) fn unavailable(detail: &str) -> ComputerError {
    ComputerError::Unsupported {
        capability: "background_only".into(),
        detail: detail.into(),
    }
}

fn contains(bounds: &Coordinate, (x, y): Position) -> bool {
    bounds.space == CoordinateSpace::DesktopPhysical
        && (bounds.point.x..bounds.point.x + bounds.extent.width).contains(&f64::from(x))
        && (bounds.point.y..bounds.point.y + bounds.extent.height).contains(&f64::from(y))
}

// Observation is preorder. A hit may include nested wrappers but must not
// span siblings or overlapping controls whose z-order UIA cannot establish.
pub(crate) fn hit_path(
    elements: &[ComputerElement],
    at: Position,
) -> Result<Vec<&ComputerElement>, ComputerError> {
    let mut hits = Vec::<&ComputerElement>::new();
    for element in elements {
        if element.offscreen
            || !element
                .bounds
                .as_ref()
                .is_some_and(|bounds| contains(bounds, at))
        {
            continue;
        }
        if !element.enabled {
            return Err(unavailable("Disabled control under background point"));
        }
        if let Some(previous) = hits.last() {
            let mut parent = element.parent_id.as_ref();
            while let Some(id) = parent {
                if *id == previous.id {
                    break;
                }
                parent = elements
                    .iter()
                    .find(|e| &e.id == id)
                    .and_then(|e| e.parent_id.as_ref());
            }
            if parent.is_none() {
                return Err(unavailable(
                    "Ambiguous background hit. Choose a semantic element",
                ));
            }
        }
        hits.push(element);
    }
    if hits.is_empty() {
        return Err(unavailable("No UIA control at background point"));
    }
    Ok(hits)
}

pub(crate) fn click_action(element: &ComputerElement) -> Result<SemanticAction, ComputerError> {
    let element_id = element.id.clone();
    let capabilities = &element.capabilities;
    match element.control_type.as_str() {
        "button" if capabilities.invokable => Ok(SemanticAction::Invoke { element_id }),
        "check_box" if capabilities.toggleable => Ok(SemanticAction::Toggle { element_id }),
        "radio_button" | "list_item" | "tab_item" if capabilities.selectable => {
            Ok(SemanticAction::Select { element_id })
        }
        _ => Err(unavailable(
            "No safe UIA click pattern at the background point",
        )),
    }
}

fn slider_value(
    slider: &ComputerElement,
    thumb: &ComputerElement,
    end: Position,
) -> Result<f64, ComputerError> {
    let unsupported =
        || unavailable("Cannot infer a unique linear slider value. Use set_range_value");
    let track = slider.bounds.as_ref().ok_or_else(unsupported)?;
    let knob = thumb.bounds.as_ref().ok_or_else(unsupported)?;
    let min = slider.range_minimum.ok_or_else(unsupported)?;
    let max = slider.range_maximum.ok_or_else(unsupported)?;
    let current = slider.range_value.ok_or_else(unsupported)?;
    if !slider.capabilities.range_adjustable
        || !(max - min).is_finite()
        || min >= max
        || !(min..=max).contains(&current)
        || !contains(track, end)
    {
        return Err(unsupported());
    }
    let (origin, length, position, width, destination) = if track.extent.width > track.extent.height
    {
        (
            track.point.x,
            track.extent.width,
            knob.point.x,
            knob.extent.width,
            end.0,
        )
    } else if track.extent.height > track.extent.width {
        (
            track.point.y,
            track.extent.height,
            knob.point.y,
            knob.extent.height,
            end.1,
        )
    } else {
        return Err(unsupported());
    };
    let travel = length - width;
    if travel <= 0.0 {
        return Err(unsupported());
    }
    // Infer direction only if the current observed thumb actually fits one
    // orientation. At the midpoint a reversed scale would be indistinguishable.
    let offset = position - origin;
    let predicted = travel * (current - min) / (max - min);
    let fraction = ((f64::from(destination) - origin - width / 2.0) / travel).clamp(0.0, 1.0);
    let value = match (
        (offset - predicted).abs() <= 2.0,
        (offset - (travel - predicted)).abs() <= 2.0,
    ) {
        (true, false) => min + fraction * (max - min),
        (false, true) => max - fraction * (max - min),
        _ => return Err(unsupported()),
    };
    Ok(value)
}

pub(crate) fn scroll_percent(
    current: f64,
    view: f64,
    extent: f64,
    delta: f64,
) -> Result<f64, ComputerError> {
    if !(0.0..=100.0).contains(&current)
        || !(0.0..100.0).contains(&view)
        || view == 0.0
        || !extent.is_finite()
        || extent <= 0.0
        || !delta.is_finite()
        || delta == 0.0
    {
        return Err(unavailable("UIA scroll geometry is unavailable"));
    }
    // UIA reports viewport/content and offset/scrollable range as percentages.
    let next = (current + 100.0 * delta * view / (extent * (100.0 - view))).clamp(0.0, 100.0);
    if next == current {
        return Err(unavailable("UIA scroll boundary reached"));
    }
    Ok(next)
}

pub(crate) fn drag_action(
    elements: &[ComputerElement],
    from: Position,
    to: Position,
) -> Result<SemanticAction, ComputerError> {
    let path = hit_path(elements, from)?;
    let [.., slider, thumb] = path.as_slice() else {
        return Err(unavailable("Drag must start on a slider thumb"));
    };
    if slider.control_type != "slider"
        || thumb.control_type != "thumb"
        || thumb.parent_id.as_ref() != Some(&slider.id)
        || !hit_path(elements, to)?
            .iter()
            .any(|hit| hit.id == slider.id)
    {
        return Err(unavailable("Drag must stay on one slider"));
    }
    Ok(SemanticAction::SetRangeValue {
        element_id: slider.id.clone(),
        value: slider_value(slider, thumb, to)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use alice_computer_use_core::{DpiScale, ElementId, Point, SemanticCapabilities, Size};

    fn control(
        id: &str,
        role: &str,
        parent: Option<&str>,
        [x, y, width, height]: [f64; 4],
    ) -> ComputerElement {
        ComputerElement {
            id: ElementId::new(id),
            parent_id: parent.map(ElementId::new),
            child_ids: vec![],
            role: role.into(),
            control_type: role.into(),
            name: None,
            automation_id: None,
            class_name: None,
            value_summary: None,
            text_summary: None,
            bounds: Some(Coordinate {
                space: CoordinateSpace::DesktopPhysical,
                point: Point { x, y },
                extent: Size { width, height },
                dpi: DpiScale::ONE,
                display_id: None,
                frame_id: None,
            }),
            enabled: true,
            focused: false,
            focusable: false,
            offscreen: false,
            toggle_state: None,
            selected: None,
            expanded: None,
            range_value: None,
            range_minimum: None,
            range_maximum: None,
            capabilities: SemanticCapabilities::default(),
        }
    }

    #[test]
    fn virtual_pointer_clips_at_edges_and_refuses_unrelated_frames() {
        let bounds = Rect {
            origin: Point { x: -101., y: 15. },
            size: Size {
                width: 14.,
                height: 16.,
            },
        };
        let pointer = VirtualPointer {
            window: WindowId::from("10"),
            pid: 101,
            bounds,
            position: (-101, 15),
        };
        let mut image = vec![0; 14 * 16 * 4];
        pointer.draw((&WindowId::from("11"), 101), bounds, &mut image);
        pointer.draw((&pointer.window, 102), bounds, &mut image);
        let mut moved = bounds;
        moved.origin.x += 1.;
        pointer.draw((&pointer.window, 101), moved, &mut image);
        assert!(image.iter().all(|v| *v == 0));
        pointer.draw((&pointer.window, 101), bounds, &mut image);
        assert_eq!(image[..4], [25, 80, 255, 255]);
        assert_eq!(image[13 * 4..14 * 4], [0; 4]);
    }

    #[test]
    fn covered_window_hit_requires_one_enabled_path_and_physical_coordinates() {
        let root = control("r", "window", None, [-800.0, 0.0, 800.0, 600.0]);
        let mut button = control("b", "button", Some("r"), [-700.0, 40.0, 100.0, 20.0]);
        button.capabilities.invokable = true;
        let mut tree = vec![root, button];
        let path = hit_path(&tree, (-700, 40)).unwrap();
        assert!(
            matches!(click_action(path.last().unwrap()),Ok(SemanticAction::Invoke { element_id }) if element_id == tree[1].id)
        );
        assert_eq!(hit_path(&tree, (-600, 41)).unwrap().len(), 1);
        assert!(hit_path(&tree, (0, 41)).is_err());
        tree[1].enabled = false;
        assert!(hit_path(&tree, (-699, 41)).is_err());
        tree[1].enabled = true;
        tree.push(control(
            "other",
            "pane",
            Some("r"),
            [-700.0, 41.0, 10.0, 10.0],
        ));
        assert!(hit_path(&tree, (-699, 41)).is_err());
        tree[2].offscreen = true;
        assert_eq!(hit_path(&tree, (-699, 41)).unwrap().len(), 2);
        tree[1].bounds.as_mut().unwrap().space = CoordinateSpace::ScreenshotPixel;
        assert!(click_action(hit_path(&tree, (-699, 41)).unwrap().last().unwrap()).is_err());
    }

    #[test]
    fn background_click_requires_a_matching_control_pattern() {
        let mut child = control("c", "check_box", None, [1., 1., 40., 40.]);
        assert!(click_action(&child).is_err());
        child.capabilities.toggleable = true;
        assert!(matches!(
            click_action(&child),
            Ok(SemanticAction::Toggle { .. })
        ));
        child.control_type = "list_item".into();
        child.capabilities.selectable = true;
        assert!(matches!(
            click_action(&child),
            Ok(SemanticAction::Select { .. })
        ));
        child.control_type = "edit".into();
        assert!(click_action(&child).is_err());
    }

    #[test]
    fn slider_drag_requires_a_thumb_and_refuses_cross_control_or_ambiguous_direction() {
        let mut slider = control("s", "slider", None, [0., 0., 110., 16.]);
        slider.capabilities.range_adjustable = true;
        slider.range_minimum = Some(0.);
        slider.range_maximum = Some(100.);
        slider.range_value = Some(25.);
        let thumb = control("t", "thumb", Some("s"), [25., 0., 10., 16.]);
        let mut tree = vec![slider, thumb];
        assert!(
            matches!(drag_action(&tree,(30,8),(80,8)), Ok(SemanticAction::SetRangeValue{value,..}) if (value-75.).abs()<1e-6)
        );
        assert!(drag_action(&tree, (15, 8), (80, 8)).is_err());
        assert!(drag_action(&tree, (30, 8), (110, 8)).is_err());
        tree[0].range_value = Some(50.);
        tree[1].bounds.as_mut().unwrap().point.x = 50.;
        assert!(drag_action(&tree, (55, 8), (80, 8)).is_err());
        tree[0].range_value = Some(75.);
        tree[0].bounds.as_mut().unwrap().extent = Size {
            width: 16.,
            height: 110.,
        };
        let knob = tree[1].bounds.as_mut().unwrap();
        knob.point = Point { x: 0., y: 25. };
        knob.extent = Size {
            width: 16.,
            height: 10.,
        };
        assert!(
            matches!(drag_action(&tree,(8,30),(8,80)), Ok(SemanticAction::SetRangeValue{value,..}) if (value-25.).abs()<1e-6)
        );
    }

    #[test]
    fn scroll_maps_one_viewport_to_uia_percent_and_refuses_invalid_ranges() {
        assert_eq!(scroll_percent(20., 20., 100., 100.).unwrap(), 45.);
        assert_eq!(scroll_percent(15., 20., 100., -100.).unwrap(), 0.);
        assert_eq!(scroll_percent(90., 20., 100., 100.).unwrap(), 100.);
        assert!(scroll_percent(0., 20., 100., -100.).is_err());
        assert!(scroll_percent(100., 20., 100., 100.).is_err());
        for view in [0., 100., -1., f64::NAN] {
            assert!(scroll_percent(20., view, 100., 100.).is_err());
        }
    }
}
