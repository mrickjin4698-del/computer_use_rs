//! Bind a visual action to the last PNG delivered on this MCP connection.
//! The sidecar owns the pixels. The adapter keeps only one metadata record.

use super::{
    tool_broker_error, tool_error, BrokerExecutionBatchContext, BrokerSessionRef, McpServer,
};
use alice_computer_use_broker::ObservationBaseline;
use alice_computer_use_core::{
    CaptureFrameMetadata, CoordinateSpace, FrameEncoding, FrameMetadataResult, FrameState,
    ScreenId, Screenshot, Window, WindowId,
};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const CAPTURE_TTL: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CaptureScope {
    Display,
    Window,
}

pub(super) struct CaptureStart {
    started: Instant,
    baseline: ObservationBaseline,
    scope: CaptureScope,
}

pub(super) struct CaptureBinding {
    id: String,
    session: BrokerSessionRef,
    start: CaptureStart,
    frame: CaptureFrameMetadata,
    target: Window,
    foreground: Option<WindowId>,
}

fn stale(message: &str) -> Value {
    tool_error(
        "STALE_CAPTURE",
        format!("{message}. Observe again before acting."),
    )
}

fn same_window(previous: &Window, current: &Window) -> bool {
    current.id == previous.id
        && current.process_id == previous.process_id
        && current.bounds == previous.bounds
        && current.screen_id == previous.screen_id
        && current.security == previous.security
        && current.active == previous.active
}

fn foreground(windows: &[Window]) -> Option<WindowId> {
    windows.iter().find(|w| w.active).map(|w| w.id.clone())
}

fn matches_window(frame: &CaptureFrameMetadata, target: &Window) -> bool {
    let Some(scale) = frame.pixel_to_desktop_scale else {
        return false;
    };
    let bounds = &target.bounds;
    let fits = |pixels: u32, size: f64, ratio: f64| {
        pixels > 0 && size > 0.0 && ratio > 0.0 && (pixels as f64 - size * ratio).abs() <= 0.5
    };
    !frame.stale_topology
        && frame.coordinate_space == CoordinateSpace::ScreenshotPixel
        && bounds.space == CoordinateSpace::DesktopPhysical
        && target
            .screen_id
            .as_ref()
            .is_none_or(|id| id == &frame.display_id)
        && frame.desktop_origin == bounds.point
        && fits(frame.width, bounds.extent.width, scale.x)
        && fits(frame.height, bounds.extent.height, scale.y)
}

impl CaptureBinding {
    pub(super) fn scope(&self) -> CaptureScope {
        self.start.scope
    }

    pub(super) fn target_id(&self) -> WindowId {
        self.target.id.clone()
    }

    fn validate_target(
        &self,
        target: Option<&Window>,
        foreground: Option<WindowId>,
    ) -> Result<(), Value> {
        if self.foreground != foreground
            || !target.is_some_and(|window| same_window(&self.target, window))
        {
            return Err(stale("The target or foreground window changed"));
        }
        Ok(())
    }

    fn validate_frame(&self, current: FrameMetadataResult) -> Result<(), Value> {
        if self.start.started.elapsed() >= CAPTURE_TTL {
            return Err(stale("Capture expired"));
        }
        if current.state != FrameState::Current
            || self.frame.stale_topology
            || current.metadata.as_ref() != Some(&self.frame)
        {
            return Err(stale("Frame was evicted, released or changed"));
        }
        Ok(())
    }

    pub(super) fn bind(
        self,
        server: &McpServer,
        session: &BrokerSessionRef,
        context: &mut BrokerExecutionBatchContext,
    ) -> Result<CaptureFrameMetadata, Value> {
        if self.session != *session {
            return Err(stale("The sidecar session changed"));
        }
        self.validate_target(context.target_window(), context.foreground_window_id())?;
        let current = server
            .broker
            .frame_metadata(session, &self.frame.frame_id)
            .map_err(|error| tool_broker_error(&error))?;
        self.validate_frame(current)?;
        context.bind_observation(self.start.baseline);
        Ok(self.frame)
    }
}

pub(super) struct EncodedFrame {
    pub(super) metadata: Value,
    screenshot: Screenshot,
}

impl EncodedFrame {
    pub(super) fn image(&self) -> Value {
        let mut image = json!({
            "type": "image",
            "mimeType": self.screenshot.metadata.mime_type,
        });
        image["data"] = Value::String(BASE64.encode(&self.screenshot.bytes));
        image
    }
}

impl McpServer {
    pub(super) fn begin_capture(&self, scope: CaptureScope) -> CaptureStart {
        CaptureStart {
            started: Instant::now(),
            baseline: self.broker.observation_baseline(),
            scope,
        }
    }

    pub(super) fn take_capture(
        &self,
        requested: Option<&str>,
    ) -> Result<Option<CaptureBinding>, Value> {
        let mut slot = self.last_capture.lock().expect("MCP capture poisoned");
        if let Some(id) = requested {
            if slot.as_ref().is_none_or(|capture| capture.id != id) {
                return Err(stale("Capture is unknown, superseded or already consumed"));
            }
            return Ok(slot.take());
        }
        // Any other action invalidates coordinates previously shown to the model.
        *slot = None;
        Ok(None)
    }

    pub(super) fn encode_observed_frame(
        &self,
        session: &BrokerSessionRef,
        start: CaptureStart,
        frame: &CaptureFrameMetadata,
        windows: &[Window],
        requested: Option<&WindowId>,
    ) -> Result<EncodedFrame, Value> {
        let encoded = self
            .broker
            .encode_frame(session, &frame.frame_id, FrameEncoding::Png)
            .map_err(|error| tool_broker_error(&error))?;
        let screenshot = encoded.screenshot;
        let image = &screenshot.metadata;
        if frame.stale_topology
            || image.mime_type != "image/png"
            || image.scale != frame.scale
            || image.dpi != frame.dpi
            || image.frame_id != frame.frame_id
            || image.display_id.as_ref() != Some(&frame.display_id)
            || image.width != frame.width
            || image.height != frame.height
            || image.desktop_origin != frame.desktop_origin
            || image.coordinate_space != frame.coordinate_space
            || image.pixel_to_desktop_scale != frame.pixel_to_desktop_scale
        {
            return Err(stale("Encoded image does not match its frame"));
        }
        let foreground = foreground(windows);
        let target = requested
            .or(foreground.as_ref())
            .and_then(|id| windows.iter().find(|window| &window.id == id));
        let mut metadata = super::frame_metadata_json(
            frame,
            &screenshot,
            encoded.cache_hit,
            encoded.encode_micros,
        );
        metadata["capture_scope"] = json!(start.scope);
        let binding = target.map(|window| {
            // Native frame counters restart with the sidecar. Include both
            // session identity and host generation in the public reference.
            let id = format!(
                "{}:{}:{}",
                session.computer_session_id, session.generation, frame.frame_id
            );
            metadata["capture_id"] = json!(id);
            metadata["capture_window_id"] = json!(window.id);
            let mut target = window.clone();
            target.title = String::new();
            CaptureBinding {
                id,
                session: session.clone(),
                start,
                frame: frame.clone(),
                target,
                foreground,
            }
        });
        *self.last_capture.lock().expect("MCP capture poisoned") = binding;
        Ok(EncodedFrame {
            metadata,
            screenshot,
        })
    }

    pub(super) fn window_frame(
        &self,
        session: &BrokerSessionRef,
        windows: &[Window],
        id: &WindowId,
    ) -> Result<CaptureFrameMetadata, Value> {
        let target = windows.iter().find(|w| &w.id == id).ok_or_else(|| {
            tool_error("INVALID_WINDOW", "window_id is not current in this session")
        })?;
        let frame = self
            .broker
            .capture_window_frame(session, id)
            .map_err(|error| tool_broker_error(&error))?;
        let current = self
            .broker
            .window_list(session)
            .map_err(|error| tool_broker_error(&error))?;
        if !matches_window(&frame, target)
            || !current.iter().any(|w| same_window(target, w))
            || foreground(windows) != foreground(&current)
        {
            return Err(stale(
                "Window geometry, identity or foreground changed during capture",
            ));
        }
        Ok(frame)
    }

    pub(super) fn capture_encoded_window(
        &self,
        session: &BrokerSessionRef,
        id: &WindowId,
    ) -> Result<EncodedFrame, Value> {
        let start = self.begin_capture(CaptureScope::Window);
        let windows = self
            .broker
            .window_list(session)
            .map_err(|error| tool_broker_error(&error))?;
        let frame = self.window_frame(session, &windows, id)?;
        self.encode_observed_frame(session, start, &frame, &windows, Some(id))
    }

    pub(super) fn capture_encoded_frame(
        &self,
        session: &BrokerSessionRef,
        screen_id: Option<ScreenId>,
        target: Option<&WindowId>,
    ) -> Result<EncodedFrame, Value> {
        let start = self.begin_capture(CaptureScope::Display);
        let (windows, frame) = if let Some(screen_id) = screen_id {
            let windows = self
                .broker
                .window_list(session)
                .map_err(|error| tool_broker_error(&error))?;
            let frame = self
                .broker
                .capture_frame(session, Some(screen_id))
                .map_err(|error| tool_broker_error(&error))?;
            (windows, frame)
        } else {
            let observation = self
                .broker
                .observe(session)
                .map_err(|error| tool_broker_error(&error))?;
            let frame = observation
                .frame
                .ok_or_else(|| tool_error("NO_FRAME", "No primary display frame"))?;
            (observation.windows, frame)
        };
        self.encode_observed_frame(session, start, &frame, &windows, target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{coordinate_from_xy, tests::test_frame};
    use alice_computer_use_core::CoordinateSpace;

    fn binding(server: &McpServer) -> CaptureBinding {
        let frame = test_frame();
        let mut bounds = coordinate_from_xy(0.0, 0.0, &frame).unwrap();
        bounds.space = CoordinateSpace::DesktopPhysical;
        bounds.frame_id = None;
        CaptureBinding {
            id: "capture".into(),
            session: BrokerSessionRef {
                computer_session_id: "session".into(),
                generation: 2,
                owner: server.owner.clone(),
            },
            start: server.begin_capture(CaptureScope::Display),
            frame,
            target: Window {
                id: "window".into(),
                active: true,
                bounds,
                process_id: Some(42),
                class_name: None,
                title: String::new(),
                screen_id: None,
                security: None,
            },
            foreground: Some("window".into()),
        }
    }

    #[test]
    fn invalid_scope_cannot_fall_through_to_the_primary_display() {
        let server = McpServer::new("missing-test-sidecar".into());
        for args in [
            json!({"window_id":null}),
            json!({"window_id":" "}),
            json!({"window_id":2}),
            json!({"screen_id":null}),
            json!({"window_id":"w","screen_id":"d"}),
        ] {
            let error = server.screenshot(args);
            assert_eq!(
                error["structuredContent"]["error"]["code"],
                "INVALID_ARGUMENTS"
            );
        }
    }

    #[test]
    fn window_frame_must_cover_exactly_its_target_in_desktop_units() {
        let server = McpServer::new("missing-test-sidecar".into());
        let CaptureBinding {
            mut frame,
            mut target,
            ..
        } = binding(&server);
        target.bounds.point = frame.desktop_origin;
        frame.pixel_to_desktop_scale = Some(alice_computer_use_core::DpiScale { x: 2.0, y: 2.0 });
        target.bounds.extent.width = frame.width as f64 / 2.0;
        target.bounds.extent.height = frame.height as f64 / 2.0;
        assert!(matches_window(&frame, &target));
        target.screen_id = Some("other".into());
        assert!(!matches_window(&frame, &target));
        target.screen_id = Some(frame.display_id.clone());
        frame.width += 1;
        assert!(!matches_window(&frame, &target));
        frame.width -= 1;
        frame.desktop_origin.x += 1.0;
        assert!(!matches_window(&frame, &target));
        frame.desktop_origin.x -= 1.0;
        frame.pixel_to_desktop_scale = None;
        assert!(!matches_window(&frame, &target));
    }

    #[test]
    fn capture_checks_topology_content_revision_and_monotonic_expiry() {
        let server = McpServer::new("missing-test-sidecar".into());
        let mut capture = binding(&server);
        let current = FrameMetadataResult {
            state: FrameState::Current,
            metadata: Some(capture.frame.clone()),
        };
        capture.validate_frame(current.clone()).unwrap();
        for state in [
            FrameState::Released,
            FrameState::Evicted,
            FrameState::Unknown,
            FrameState::StaleTopology,
        ] {
            assert!(capture
                .validate_frame(FrameMetadataResult {
                    state,
                    ..current.clone()
                })
                .is_err());
        }
        let mut changed = current.clone();
        changed.metadata.as_mut().unwrap().content_revision += 1;
        assert!(capture.validate_frame(changed).is_err());
        capture.start.started -= CAPTURE_TTL;
        let error = capture.validate_frame(current).unwrap_err();
        assert_eq!(error["structuredContent"]["error"]["code"], "STALE_CAPTURE");
    }

    #[test]
    fn capture_checks_target_identity_and_is_invalidated_by_other_input() {
        let server = McpServer::new("missing-test-sidecar".into());
        let capture = binding(&server);
        let foreground = capture.foreground.clone();
        let mut target = capture.target.clone();
        capture
            .validate_target(Some(&target), foreground.clone())
            .unwrap();
        assert!(capture.validate_target(Some(&target), None).is_err());
        target.process_id = Some(73);
        assert!(capture.validate_target(Some(&target), foreground).is_err());
        *server.last_capture.lock().unwrap() = Some(capture);
        assert!(server.take_capture(Some("superseded")).is_err());
        server.take_capture(None).unwrap();
        assert!(server.take_capture(Some("capture")).is_err());
    }
}
