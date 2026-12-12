//! Browser identities, desktop windows and screenshot coordinates are distinct.
//! Bind them using the live child process and re-check the selection before input.
use super::{
    browser::browser_error, tool_broker_error, tool_error, tool_success, BrokerSessionRef,
    CaptureFrameMetadata, ComputerAction, ComputerPointerAction, Coordinate, CoordinateSpace,
    McpServer, ObjectArgs,
};
use alice_computer_use_broker::browser::{DesktopProbe, DesktopTab};
use alice_computer_use_core::Window;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Inspect,
    Activate,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DesktopRequest {
    target_id: String,
    tab_id: String,
    action: Action,
}

pub(super) struct Guard {
    target: String,
    tab: String,
}

fn mismatch() -> Value {
    tool_error(
        "BROWSER_WINDOW_MISMATCH",
        "Expected one current native window owned by the visible browser. Inspect again.",
    )
}

fn owned_window<'a>(windows: &'a [Window], tab: &DesktopTab) -> Result<&'a Window, Value> {
    // macOS CDP bounds and Quartz use points. Windows native coordinates
    // are physical pixels, so require one unique window for that process.
    let mut owned = windows.iter().filter(|w| {
        let b = &w.bounds;
        w.process_id == Some(tab.process_id)
            && (!cfg!(target_os = "macos")
                || [b.point.x, b.point.y, b.extent.width, b.extent.height]
                    .into_iter()
                    .zip(tab.bounds)
                    .all(|(actual, reported)| (actual - f64::from(reported)).abs() <= 1.0))
    });
    let window = owned.next().ok_or_else(mismatch)?;
    if owned.next().is_some() {
        return Err(mismatch());
    }
    Ok(window)
}

fn selected(tab: &DesktopTab) -> Result<(), Value> {
    if !tab.visible {
        return Err(tool_error(
            "BROWSER_TAB_NOT_VISIBLE",
            "Check browser_desktop and explicitly select the intended tab before native input",
        ));
    }
    Ok(())
}

impl Guard {
    pub(super) fn parse(args: &ObjectArgs, has_input: bool) -> Result<Option<Self>, Value> {
        if !args.value.contains_key("browser_target_id")
            && !args.value.contains_key("browser_tab_id")
        {
            return Ok(None);
        }
        let id = |key| {
            args.optional_string(key)?
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| {
                    tool_error(
                        "INVALID_ARGUMENTS",
                        "Pass browser_target_id, browser_tab_id and window_id together",
                    )
                })
        };
        id("window_id")?;
        if !has_input {
            return Err(tool_error(
                "INVALID_ARGUMENTS",
                "Browser binding requires desktop input",
            ));
        }
        Ok(Some(Self {
            target: id("browser_target_id")?,
            tab: id("browser_tab_id")?,
        }))
    }

    pub(super) fn preflight(
        &self,
        server: &McpServer,
        expected: Option<&crate::WindowId>,
    ) -> Result<(), Value> {
        let tab = server
            .browser
            .desktop(&self.target, &self.tab, DesktopProbe::Inspect)
            .map_err(browser_error)?;
        selected(&tab)?;
        let session = server.session()?;
        let windows = server
            .broker
            .window_list(&session)
            .map_err(|e| tool_broker_error(&e))?;
        if Some(&owned_window(&windows, &tab)?.id) != expected {
            return Err(mismatch());
        }
        Ok(())
    }

    pub(super) fn verify(
        &self,
        server: &McpServer,
        session: &BrokerSessionRef,
        expected: Option<&Window>,
    ) -> Result<(), Value> {
        let expected = expected.ok_or_else(mismatch)?;
        let windows = server
            .broker
            .window_list(session)
            .map_err(|e| tool_broker_error(&e))?;
        let tab = server
            .browser
            .desktop(&self.target, &self.tab, DesktopProbe::BeforeInput)
            .map_err(browser_error)?;
        verify_input(&windows, &tab, expected)
    }
}

fn verify_input(windows: &[Window], tab: &DesktopTab, expected: &Window) -> Result<(), Value> {
    let found = owned_window(windows, tab)?;
    // macOS keyboard input can be PID-directed. A popup or another
    // window ahead of this window in the process can receive it.
    if windows
        .iter()
        .find(|w| w.process_id == Some(tab.process_id))
        .map(|w| &w.id)
        != Some(&found.id)
    {
        return Err(mismatch());
    }
    if expected.id != found.id
        || expected.process_id != found.process_id
        || expected.bounds != found.bounds
    {
        return Err(mismatch());
    }
    selected(tab)
}

// Check every waypoint, including those in a modified drag, before starting
// the batch. Native input continues to use screenshot pixels, never CSS pixels.
pub(super) fn check_points(
    action: &ComputerAction,
    frame: Option<&CaptureFrameMetadata>,
    target: Option<&Window>,
) -> Result<(), Value> {
    let check = |at: &Coordinate| {
        let bounds = &target.ok_or_else(mismatch)?.bounds;
        let frame = frame.ok_or_else(mismatch)?;
        let scale = frame.pixel_to_desktop_scale.unwrap_or(frame.scale);
        let x = frame.desktop_origin.x + at.point.x / scale.x;
        let y = frame.desktop_origin.y + at.point.y / scale.y;
        if at.space == CoordinateSpace::ScreenshotPixel
            && at.frame_id.as_ref() == Some(&frame.frame_id)
            && bounds.space == CoordinateSpace::DesktopPhysical
            && scale.x > 0.0
            && scale.y > 0.0
            && x >= bounds.point.x
            && y >= bounds.point.y
            && x < bounds.point.x + bounds.extent.width
            && y < bounds.point.y + bounds.extent.height
        {
            Ok(())
        } else {
            Err(tool_error(
                "INVALID_COORDINATE",
                "Browser-bound input must stay inside the native window",
            ))
        }
    };
    match action {
        ComputerAction::Click { at }
        | ComputerAction::DoubleClick { at }
        | ComputerAction::RightClick { at }
        | ComputerAction::MiddleClick { at, .. }
        | ComputerAction::Scroll { at, .. }
        | ComputerAction::MovePointer { to: at }
        | ComputerAction::TypeText { at: Some(at), .. } => check(at),
        ComputerAction::Drag { from, to, .. } => check(from).and_then(|_| check(to)),
        ComputerAction::ModifiedPointer { action, .. } => match action {
            ComputerPointerAction::Drag { path, .. } => path.iter().try_for_each(check),
            ComputerPointerAction::Click { at, .. }
            | ComputerPointerAction::Scroll { at, .. }
            | ComputerPointerAction::Move { to: at } => check(at),
        },
        ComputerAction::TypeText { at: None, .. }
        | ComputerAction::KeyPress { .. }
        | ComputerAction::Hotkey { .. } => Ok(()),
        _ => Err(tool_error(
            "INVALID_ACTION",
            "Unsupported browser-bound action",
        )),
    }
}

impl McpServer {
    pub(super) fn browser_desktop(&self, arguments: Value) -> Value {
        let Ok(request) = serde_json::from_value::<DesktopRequest>(arguments) else {
            return tool_error(
                "INVALID_ARGUMENTS",
                "Specify target_id, tab_id and inspect or activate",
            );
        };
        self.bridge(request).unwrap_or_else(|e| e)
    }

    fn bridge(&self, req: DesktopRequest) -> Result<Value, Value> {
        let probe = |kind| {
            self.browser
                .desktop(&req.target_id, &req.tab_id, kind)
                .map_err(browser_error)
        };
        // Reject stale bindings and unsupported profiles before starting a sidecar.
        let mut tab = probe(DesktopProbe::Inspect)?;
        let session = self.session()?;
        let windows = || {
            self.broker
                .window_list(&session)
                .map_err(|e| tool_broker_error(&e))
        };
        let mut list = windows()?;
        let id = owned_window(&list, &tab)?.id.clone();
        if matches!(req.action, Action::Activate) {
            let lease = self
                .broker
                .acquire_desktop_lease(&session)
                .map_err(|e| tool_broker_error(&e))?;
            let result = probe(DesktopProbe::Activate);
            let _ = self.broker.release_desktop_lease(&lease);
            tab = result?;
            list = windows().map_err(activation_uncertain)?;
        } else {
            tab = probe(DesktopProbe::Inspect)?;
        }
        let window = owned_window(&list, &tab)
            .and_then(|w| if w.id == id { Ok(w) } else { Err(mismatch()) })
            .map_err(|e| match req.action {
                Action::Activate => activation_uncertain(e),
                Action::Inspect => e,
            })?;
        let data = json!({
            "target_id":req.target_id, "tab_id":req.tab_id,
            "window_id":window.id, "window":window,
            "active":window.active, "tab_visible":tab.visible,
        });
        let text = data.to_string();
        Ok(tool_success(data, &text))
    }
}

fn activation_uncertain(mut error: Value) -> Value {
    error["structuredContent"]["error"]["retryable"] = json!(false);
    error["structuredContent"]["error"]["outcome_unknown"] = json!(true);
    error
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{coordinate_from_xy, tests::test_frame, MouseButton, Point, Size};
    use alice_computer_use_broker::{browser::BrowserBroker, ComputerApprovalProfile};
    use alice_computer_use_core::DpiScale;

    fn window(id: &str, pid: u32) -> Window {
        let mut bounds = coordinate_from_xy(10.0, 20.0, &test_frame()).unwrap();
        bounds.frame_id = None;
        bounds.space = CoordinateSpace::DesktopPhysical;
        bounds.extent = Size {
            width: 100.0,
            height: 80.0,
        };
        Window {
            id: id.into(),
            process_id: Some(pid),
            class_name: None,
            bounds,
            active: true,
            title: "Same title".into(),
            screen_id: None,
            security: None,
        }
    }

    #[test]
    fn wrong_process_ambiguous_windows_and_hidden_tabs_block_native_input() {
        let main = window("main", 42);
        let unrelated = window("other", 7);
        let mut tab = DesktopTab {
            process_id: 42,
            visible: true,
            bounds: [10, 20, 100, 80],
        };
        let windows = [unrelated.clone(), main.clone()];
        assert_eq!(owned_window(&windows, &tab).unwrap().id, main.id);
        assert!(verify_input(&windows, &tab, &main).is_ok());
        assert!(verify_input(&windows, &tab, &unrelated).is_err());
        assert!(verify_input(&[main.clone(), window("twin", 42)], &tab, &main).is_err());
        let mut moved = main.clone();
        moved.bounds.point.y += 5.0;
        assert!(verify_input(&[moved], &tab, &main).is_err());
        let mut popup = window("bubble", 42);
        popup.bounds.extent.width = 40.0;
        let blocked = [popup, main.clone()];
        if cfg!(target_os = "macos") {
            assert_eq!(owned_window(&blocked, &tab).unwrap().id, main.id);
        }
        assert!(verify_input(&blocked, &tab, &main).is_err());
        tab.visible = false;
        assert_eq!(
            verify_input(&windows, &tab, &main).unwrap_err()["structuredContent"]["error"]["code"],
            "BROWSER_TAB_NOT_VISIBLE"
        );
    }

    #[test]
    fn scaled_pointer_paths_check_all_waypoints_and_exclude_far_edge() {
        let mut frame = test_frame();
        frame.desktop_origin = Point { x: -50.0, y: 0.0 };
        frame.pixel_to_desktop_scale = Some(DpiScale { x: 2.0, y: 2.0 });
        let target = window("main", 42);
        let drag = |x, y| {
            let point = |x, y| coordinate_from_xy(x, y, &frame).unwrap();
            let action = ComputerAction::ModifiedPointer {
                action: ComputerPointerAction::Drag {
                    path: vec![point(120.0, 40.0), point(x, y), point(180.0, 80.0)],
                    button: MouseButton::Left,
                },
                modifiers: Vec::new(),
            };
            check_points(&action, Some(&frame), Some(&target))
        };
        assert!(drag(319.0, 199.0).is_ok());
        assert!(drag(320.0, 199.0).is_err());
        assert!(drag(120.0, 39.0).is_err());
        assert!(drag(120.0, 200.0).is_err());
    }

    #[test]
    fn malformed_or_stale_bindings_and_global_shortcuts_do_not_start_a_sidecar() {
        let mut server = McpServer::new("missing-sidecar".into());
        server.browser = BrowserBroker::new(ComputerApprovalProfile::Autonomous);
        let ids = json!({"window_id":"w","browser_target_id":"t","browser_tab_id":"b"});
        for (mut args, actions, code) in [
            (
                json!({"window_id":"w","browser_tab_id":"tab"}),
                json!([{"type":"type","text":"x"}]),
                "INVALID_ARGUMENTS",
            ),
            (
                json!({"browser_target_id":"t","browser_tab_id":"b"}),
                json!([{"type":"click","x":0,"y":0}]),
                "INVALID_ARGUMENTS",
            ),
            (
                json!({"browser_target_id":null,"browser_tab_id":null}),
                json!([{"type":"type","text":"x"}]),
                "INVALID_ARGUMENTS",
            ),
            (
                ids.clone(),
                json!([{"type":"screenshot"}]),
                "INVALID_ARGUMENTS",
            ),
            (
                ids.clone(),
                json!([{"type":"type","text":"x"},{"type":"keypress","keys":["alt","tab"]}]),
                "INVALID_ACTION",
            ),
            (
                ids,
                json!([{"type":"type","text":"x"}]),
                "BROWSER_TARGET_STALE",
            ),
        ] {
            args["actions"] = actions;
            let response = server
                .handle_tool_call(json!({"name":"computer_use", "arguments":args}))
                .unwrap();
            assert_eq!(response["structuredContent"]["error"]["code"], code);
            assert!(server.session.lock().unwrap().is_none());
        }
    }
}
