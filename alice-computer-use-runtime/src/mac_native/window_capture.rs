//! Independent window images. Neither implementation captures a display.
use super::*;
use serde_json::{json, Value};

const INCLUDING_WINDOW: u32 = 1 << 3;
const BOUNDS_IGNORE_FRAMING: u32 = 1;
const BEST_RESOLUTION: u32 = 1 << 3;

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    static CGRectNull: CGRect;
    fn CGWindowListCreateImage(bounds: CGRect, list: u32, window: u32, options: u32) -> CGImageRef;
}

#[derive(Clone, Copy)]
pub(super) struct WindowTarget {
    pub(super) number: u32,
    pub(super) pid: i32,
}

impl WindowTarget {
    pub(super) fn parse(id: &WindowId) -> Result<Self, ComputerError> {
        let invalid = || ComputerError::InvalidWindow("expected a macOS window id".into());
        let (number, pid) = id
            .as_str()
            .strip_prefix("mac-window-")
            .and_then(|s| s.split_once('-'))
            .ok_or_else(invalid)?;
        let number: u32 = number.parse().map_err(|_| invalid())?;
        let pid: i32 = pid.parse().map_err(|_| invalid())?;
        if number == 0 || pid <= 0 || id.as_str() != format!("mac-window-{number}-{pid}") {
            return Err(invalid());
        }
        Ok(Self { number, pid })
    }

    pub(super) fn bounds(self) -> Result<Rect, ComputerError> {
        // Ask WindowServer only for this ID. Do not inspect titles, AX focus
        // or stacking order: two identical windows may cover each other.
        let list = unsafe { CGWindowListCopyWindowInfo(INCLUDING_WINDOW, self.number) };
        if list.is_null() {
            return Err(ComputerError::TargetUnavailable(
                "window list unavailable".into(),
            ));
        }
        let bounds = if unsafe { CFArrayGetCount(list) } == 1 {
            let info = unsafe { CFArrayGetValueAtIndex(list, 0) } as CFDictionaryRef;
            self.checked_bounds(info)
        } else {
            None
        };
        unsafe { CFRelease(list) };
        bounds.ok_or_else(|| {
            ComputerError::TargetUnavailable(
                "window is missing, off-screen or has a different owner".into(),
            )
        })
    }

    fn checked_bounds(self, info: CFDictionaryRef) -> Option<Rect> {
        if info.is_null()
            || dictionary_i32(info, "kCGWindowNumber")? as u32 != self.number
            || dictionary_i32(info, "kCGWindowOwnerPID")? != self.pid
            || dictionary_i32(info, "kCGWindowLayer")? != 0
            || !dictionary_bool(info, "kCGWindowIsOnscreen")?
        {
            return None;
        }
        window_bounds(info)
    }

    fn capture(
        self,
        helper: Option<&SwiftCaptureClient>,
        bounds: Rect,
    ) -> Result<NativeCapture, ComputerError> {
        if let Some(helper) = helper {
            let request = json!({
                "method": "capture_window", "window_id": self.number, "process_id": self.pid,
                "x": bounds.origin.x, "y": bounds.origin.y,
                "width": bounds.size.width, "height": bounds.size.height,
            });
            match helper.capture(request) {
                Err(ComputerError::Unsupported { .. }) => {} // pre-window helper
                result => return result,
            }
        }
        // Legacy single-window API for sidecars without the new Swift bundle.
        // Preflight only: a background operation may never activate Settings.
        if unsafe { CGPreflightScreenCaptureAccess() } == 0 {
            return Err(ComputerError::AccessDenied(
                "window capture requires Screen Recording permission".into(),
            ));
        }
        let image = unsafe {
            CGWindowListCreateImage(
                CGRectNull,
                INCLUDING_WINDOW,
                self.number,
                BOUNDS_IGNORE_FRAMING | BEST_RESOLUTION,
            )
        };
        if image.is_null() {
            return Err(ComputerError::TargetUnavailable(
                "window image unavailable".into(),
            ));
        }
        let result = unsafe { image_to_bgra(image) };
        unsafe { CGImageRelease(image) };
        result
    }
}

pub(super) fn validate_reply(request: &Value, reply: &Value) -> Result<(), ComputerError> {
    if reply["ok"] == true {
        if reply["window_id"] != request["window_id"]
            || reply["process_id"] != request["process_id"]
        {
            return Err(ComputerError::TargetUnavailable(
                "window capture identity mismatch".into(),
            ));
        }
        return Ok(());
    }
    // Do not expose arbitrary helper diagnostics through the public protocol.
    Err(match reply["error"].as_str() {
        Some("unknown helper method or missing display_id") => ComputerError::Unsupported {
            capability: "window_capture".into(),
            detail: "legacy Swift helper".into(),
        },
        Some("permission_denied") => ComputerError::AccessDenied(
            "window capture requires Screen Recording permission for Alice Computer Native".into(),
        ),
        Some("target_unavailable") => {
            ComputerError::TargetUnavailable("window is unavailable or its geometry changed".into())
        }
        _ => ComputerError::Backend("independent window capture failed".into()),
    })
}

fn validate_pixels(capture: &NativeCapture, bounds: Rect) -> Result<(), ComputerError> {
    let (pixels, width, height, _) = capture;
    let scale = capture_pixel_scale(bounds, *width, *height);
    // Integer pixel rounding can introduce up to one pixel of aspect error.
    if (scale.x - scale.y).abs() * bounds.size.width.min(bounds.size.height) > 1.0 {
        return Err(ComputerError::StaleDisplay(
            "window capture dimensions changed".into(),
        ));
    }
    // WindowServer can return transparent black when the target cannot be read.
    if pixels.chunks_exact(4).all(|pixel| pixel[3] == 0) {
        return Err(ComputerError::TargetUnavailable(
            "window returned no visible pixels".into(),
        ));
    }
    Ok(())
}

impl MacNativeBackend {
    pub(super) fn capture_native_window(
        &mut self,
        session: &ComputerSessionId,
        id: &WindowId,
    ) -> Result<CaptureFrameMetadata, ComputerError> {
        let started = Instant::now();
        let target = WindowTarget::parse(id)?;
        let bounds = target.bounds()?;
        let display = display_for_rect(&self.topology()?.topology, bounds).ok_or_else(|| {
            ComputerError::TargetUnavailable("window does not intersect a display".into())
        })?;
        let capture = target.capture(self.swift_capture_client()?, bounds)?;
        if target.bounds()? != bounds {
            return Err(ComputerError::StaleDisplay(
                "window moved or resized during capture".into(),
            ));
        }
        validate_pixels(&capture, bounds)?;
        self.store_capture(session, &display, bounds, Some(id), capture, started)
    }

    /// Check before *any* global side effect, including focus and modifiers.
    pub(super) fn validate_takeover_frames(
        &self,
        session: &ComputerSessionId,
        action: &ComputerAction,
    ) -> Result<(), ComputerError> {
        let check = |point: &Coordinate| {
            if point.space == CoordinateSpace::ScreenshotPixel || point.frame_id.is_some() {
                self.coordinate(session, point)?;
            }
            Ok(())
        };
        match action {
            ComputerAction::MovePointer { to: at }
            | ComputerAction::Click { at }
            | ComputerAction::DoubleClick { at }
            | ComputerAction::RightClick { at }
            | ComputerAction::MiddleClick { at, .. }
            | ComputerAction::TripleClick { at, .. }
            | ComputerAction::ModifierClick { at, .. }
            | ComputerAction::MouseDown { at, .. }
            | ComputerAction::MouseUp { at, .. }
            | ComputerAction::Scroll { at, .. }
            | ComputerAction::TypeText { at: Some(at), .. } => check(at),
            ComputerAction::Drag { from, to, .. } => {
                check(from)?;
                check(to)
            }
            ComputerAction::ModifiedPointer { action, .. } => match action {
                ComputerPointerAction::Click { at, .. }
                | ComputerPointerAction::Move { to: at }
                | ComputerPointerAction::Scroll { at, .. } => check(at),
                ComputerPointerAction::Drag { path, .. } => path.iter().try_for_each(check),
            },
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window() -> WindowRecord {
        WindowRecord {
            id: WindowId::from("mac-window-42-7"),
            title: "Same".into(),
            owner_name: "Fixture".into(),
            process_id: 7,
            bounds: Rect {
                origin: Point { x: -100.0, y: 42.0 },
                size: Size {
                    width: 8.0,
                    height: 6.0,
                },
            },
            active: false,
        }
    }

    #[test]
    fn core_graphics_converts_padded_rgba_to_top_down_bgra() {
        extern "C" {
            fn CGBitmapContextCreateImage(context: *mut c_void) -> CGImageRef;
        }
        // Two rows (red above blue), padded to twice the packed stride.
        let mut source = [255u8, 0, 0, 255, 0, 0, 0, 0, 0, 0, 255, 255, 0, 0, 0, 0];
        let (pixels, width, height, stride) = unsafe {
            let space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
            assert!(!space.is_null());
            let context =
                CGBitmapContextCreate(source.as_mut_ptr().cast(), 1, 2, 8, 8, space, 0x4001);
            CGColorSpaceRelease(space);
            assert!(!context.is_null());
            let image = CGBitmapContextCreateImage(context);
            CGContextRelease(context);
            assert!(!image.is_null());
            let result = image_to_bgra(image);
            CGImageRelease(image);
            result.unwrap()
        };
        assert_eq!((width, height, stride), (1, 2, 4));
        assert_eq!(pixels, [0, 0, 255, 255, 255, 0, 0, 255]);
    }

    #[test]
    fn window_target_requires_canonical_window_number_and_pid() {
        let target = WindowTarget::parse(&window().id).unwrap();
        assert_eq!((target.number, target.pid), (42, 7));
        for id in [
            "42",
            "mac-window-0-7",
            "mac-window-42-0",
            "mac-window-42-7x",
            "mac-window-042-7",
            "mac-window-42--1",
        ] {
            assert!(WindowTarget::parse(&WindowId::from(id)).is_err());
        }
    }

    #[test]
    fn rejects_unbound_or_mismatched_window_images_and_redacts_helper_errors() {
        let request = json!({"window_id":42, "process_id":7});
        assert!(
            validate_reply(&request, &json!({"ok":true,"window_id":42,"process_id":7})).is_ok()
        );
        for reply in [
            json!({"ok":true, "display_id":42}),
            json!({"ok":true, "window_id":43, "process_id":7}),
            json!({"ok":true, "window_id":42, "process_id":8}),
            json!({"ok":false, "error":"secret title"}),
            json!({"ok":false, "error":"permission_denied"}),
        ] {
            let error = validate_reply(&request, &reply).unwrap_err();
            assert!(!error.to_string().contains("secret"));
            assert!(!matches!(error, ComputerError::Unsupported { .. }));
        }
        let legacy = json!({"ok":false,"error":"unknown helper method or missing display_id"});
        assert!(matches!(
            validate_reply(&request, &legacy),
            Err(ComputerError::Unsupported { .. })
        ));
    }

    #[test]
    fn transparent_or_distorted_window_is_unavailable() {
        let bounds = window().bounds;
        let capture = (vec![0; 16 * 12 * 4], 16, 12, 64);
        assert!(validate_pixels(&capture, bounds).is_err());
        let capture = (vec![255; 16 * 16 * 4], 16, 16, 64);
        assert!(validate_pixels(&capture, bounds).is_err());
        let capture = (vec![255; 16 * 12 * 4], 16, 12, 64);
        assert!(validate_pixels(&capture, bounds).is_ok());
    }

    #[test]
    fn window_frame_is_bound_to_session_window_geometry_and_background_route() {
        let mut backend = MacNativeBackend::new();
        backend.topology = Some(MacTopology {
            topology: DisplayTopology::from_displays(vec![], 1),
            displays: HashMap::new(),
        });
        let session = ComputerSessionId::from("owner");
        let target = window();
        let frame = backend
            .store_capture(
                &session,
                &DisplayId::from("screen"),
                target.bounds,
                Some(&target.id),
                (vec![255; 16 * 12 * 4], 16, 12, 64),
                Instant::now(),
            )
            .unwrap();
        assert_eq!(frame.desktop_origin, target.bounds.origin);
        assert_eq!(frame.scale, DpiScale { x: 2.0, y: 2.0 });
        let at = Coordinate {
            space: CoordinateSpace::ScreenshotPixel,
            point: Point { x: 8.0, y: 6.0 },
            extent: Size {
                width: 16.0,
                height: 12.0,
            },
            dpi: frame.dpi,
            display_id: Some(frame.display_id),
            frame_id: Some(frame.frame_id.clone()),
        };
        let (point, _) = backend
            .background_coordinate(&session, &at, &target)
            .unwrap();
        assert_eq!((point.x, point.y), (-96.0, 45.0));
        assert!(backend.coordinate(&session, &at).is_err());
        assert!(backend
            .background_coordinate(&ComputerSessionId::from("other"), &at, &target)
            .is_err());
        let mut other = window();
        other.id = WindowId::from("mac-window-43-7");
        assert!(backend
            .background_coordinate(&session, &at, &other)
            .is_err());
        let mut moved = window();
        moved.bounds.origin.x += 1.0;
        assert!(matches!(
            backend.background_coordinate(&session, &at, &moved),
            Err(ComputerError::StaleDisplay(_))
        ));
        let desktop = Coordinate {
            space: CoordinateSpace::DesktopPhysical,
            frame_id: None,
            ..at.clone()
        };
        for action in [
            ComputerAction::Click { at: at.clone() },
            ComputerAction::Drag {
                from: desktop.clone(),
                to: at.clone(),
                button: MouseButton::Left,
            },
            ComputerAction::ModifiedPointer {
                action: ComputerPointerAction::Drag {
                    path: vec![desktop.clone(), at.clone(), desktop],
                    button: MouseButton::Left,
                },
                modifiers: vec!["shift".into()],
            },
        ] {
            assert!(backend.validate_takeover_frames(&session, &action).is_err());
        }
        let store = backend.frame_store_mut(&session);
        assert!(!store.encode(&frame.frame_id, 1).unwrap().1);
        assert!(store.encode(&frame.frame_id, 1).unwrap().1);
        store.release(&frame.frame_id);
        assert!(backend
            .background_coordinate(&session, &at, &target)
            .is_err());
    }
}
