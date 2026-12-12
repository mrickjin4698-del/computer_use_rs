//! Bounded semantic reads. Only the final tree is serialized and only the
//! final desktop observation can capture a frame.
use super::{
    tool_broker_error, tool_error, tool_success_with_image, BrokerSessionRef, CaptureScope,
    McpServer, ObjectArgs,
};
use alice_computer_use_core::{
    ComputerElement, ComputerObservation, SemanticCapabilities, SemanticObservation, Window,
    WindowId,
};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_millis(100);

struct ElementQuery {
    role: Option<String>,
    text: Option<String>,
    actionable_only: bool,
}

fn invalid(reason: &str) -> Value {
    tool_error("INVALID_ARGUMENTS", reason)
}

impl ElementQuery {
    fn parse(args: &ObjectArgs) -> Result<Option<Self>, Value> {
        if !args.value.contains_key("query") {
            return Ok(None);
        }
        let object = args.object("query")?;
        if object.is_empty()
            || object
                .keys()
                .any(|key| !matches!(key.as_str(), "role" | "text" | "actionable_only"))
        {
            return Err(invalid(
                "query requires one or more of role, text, actionable_only",
            ));
        }
        let term = |key| {
            object.get(key).map(|value| {
                value.as_str()
                    .filter(|s| !s.trim().is_empty() && s.chars().count() <= 256)
                    .map(str::to_lowercase)
                    .ok_or_else(|| invalid("query.role and query.text must be non-blank strings up to 256 characters"))
            }).transpose()
        };
        let actionable_only = match object.get("actionable_only") {
            Some(Value::Bool(value)) => *value,
            None => false,
            _ => return Err(invalid("query.actionable_only must be boolean")),
        };
        let query = Self {
            role: term("role")?,
            text: term("text")?,
            actionable_only,
        };
        if query.role.is_none() && query.text.is_none() && !query.actionable_only {
            return Err(invalid("query needs a role, text or actionable_only=true"));
        }
        Ok(Some(query))
    }

    fn matches(&self, element: &ComputerElement) -> bool {
        if self.actionable_only
            && (!element.enabled
                || element.offscreen
                || (!element.focusable && element.capabilities == SemanticCapabilities::default()))
        {
            return false;
        }
        if self
            .role
            .as_ref()
            .is_some_and(|role| element.role.to_lowercase() != *role)
        {
            return false;
        }
        self.text.as_ref().is_none_or(|text| {
            [&element.name, &element.text_summary, &element.value_summary]
                .into_iter()
                .flatten()
                .any(|s| s.to_lowercase().contains(text))
        })
    }

    fn poll(
        &self,
        wait: Duration,
        mut read: impl FnMut() -> Result<SemanticObservation, Value>,
    ) -> Result<(SemanticObservation, Value), Value> {
        let start = Instant::now();
        let mut attempts = 0;
        loop {
            // Each successful native read may invalidate the previous IDs.
            // Never accumulate matches across generations or retry a failure.
            let mut tree = read()?;
            attempts += 1;
            let scanned = tree.elements.len();
            tree.elements.retain(|element| self.matches(element));
            let matched = tree.elements.len();
            let remaining = wait.saturating_sub(start.elapsed());
            if matched == 0 && !remaining.is_zero() {
                std::thread::sleep(remaining.min(POLL_INTERVAL));
                // Never start another (potentially slow) native RPC at the deadline.
                if start.elapsed() < wait {
                    continue;
                }
            }
            tree.metadata.element_count = matched;
            let stats = json!({
                "matched_count": matched, "scanned_count": scanned,
                "attempts": attempts, "timed_out": !wait.is_zero() && matched == 0
            });
            return Ok((tree, stats));
        }
    }
}

fn compact_elements(tree: &mut Value) {
    let Some(elements) = tree["elements"].as_array_mut() else {
        return;
    };
    for element in elements {
        // Keep explicit false states (e.g. unchecked, collapsed or disabled).
        if let Some(fields) = element.as_object_mut() {
            fields.retain(|key, value| key != "child_ids" && !value.is_null());
        }
        if let Some(flags) = element["capabilities"].as_object_mut() {
            flags.retain(|_, value| value.as_bool() != Some(false));
        }
    }
}

fn current_window<'a>(
    windows: &'a [Window],
    id: Option<&WindowId>,
) -> Result<Option<&'a Window>, Value> {
    id.map(|id| {
        windows
            .iter()
            .find(|w| &w.id == id)
            .ok_or_else(|| tool_error("INVALID_WINDOW", "window_id is not current in this session"))
    })
    .transpose()
}

impl McpServer {
    pub(super) fn observe(&self, arguments: Value) -> Value {
        self.try_observe(arguments).unwrap_or_else(|error| error)
    }

    fn desktop(
        &self,
        session: &BrokerSessionRef,
        frame: bool,
    ) -> Result<ComputerObservation, Value> {
        if frame {
            return self
                .broker
                .observe(session)
                .map_err(|e| tool_broker_error(&e));
        }
        let windows = self
            .broker
            .window_list(session)
            .map_err(|e| tool_broker_error(&e))?;
        Ok(ComputerObservation {
            session_id: session.computer_session_id.clone(),
            screens: Vec::new(),
            active_window: windows.iter().find(|w| w.active).map(|w| w.id.clone()),
            windows,
            screenshot: None,
            frame: None,
            display_topology: None,
        })
    }

    fn try_observe(&self, arguments: Value) -> Result<Value, Value> {
        let args = ObjectArgs::new(arguments)?;
        let window_id = args.optional_string("window_id")?.map(WindowId::new);
        let semantic = args.boolean("semantic", false)?;
        let include_screenshot = args.boolean("include_screenshot", false)?;
        let screenshot_metadata = args.boolean("screenshot_metadata", false)? || include_screenshot;
        let scope = match args.value.get("screenshot_scope") {
            None => CaptureScope::Display,
            Some(value) if value == "display" => CaptureScope::Display,
            Some(value) if value == "window" => {
                if !screenshot_metadata
                    || window_id
                        .as_ref()
                        .is_none_or(|id| id.as_str().trim().is_empty())
                {
                    return Err(invalid("Window capture requires window_id and include_screenshot or screenshot_metadata"));
                }
                CaptureScope::Window
            }
            Some(_) => return Err(invalid("screenshot_scope must be display or window")),
        };
        let capture_display = screenshot_metadata && scope == CaptureScope::Display;
        let display_metadata = args.boolean("display_metadata", false)? || screenshot_metadata;
        let capabilities = args.boolean("capabilities", false)?;
        let limits = args.limits()?;
        let compact = args.boolean("compact", false)?;
        let query = ElementQuery::parse(&args)?;
        let wait_ms = args.u32("wait_ms", 0)?;
        if (semantic || capabilities) && window_id.is_none() {
            return Err(invalid(
                "semantic or capabilities requires a scoped window_id",
            ));
        }
        if (compact || query.is_some()) && !semantic {
            return Err(invalid("compact and query require semantic=true"));
        }
        if wait_ms > 10_000 || (args.value.contains_key("wait_ms") && query.is_none()) {
            return Err(invalid("wait_ms requires a query and must be 0..10000"));
        }
        let session = self.session()?;
        let mut capture_start =
            (include_screenshot && wait_ms == 0).then(|| self.begin_capture(scope));
        let mut observation = self.desktop(&session, capture_display && wait_ms == 0)?;
        let mut target_window = current_window(&observation.windows, window_id.as_ref())?;

        // A platform capability probe may itself walk the tree. Keep it
        // before the final semantic read so returned IDs are still current.
        let capability_profile = window_id
            .as_ref()
            .filter(|_| capabilities)
            .map(|id| self.broker.capability_probe(&session, id))
            .transpose()
            .map_err(|e| tool_broker_error(&e))?;

        let mut stats = None;
        let semantic_observation = if let Some(id) = window_id.as_ref().filter(|_| semantic) {
            let read = || {
                self.broker
                    .semantic_observe(&session, id, limits)
                    .map_err(|e| tool_broker_error(&e))
            };
            if let Some(query) = query {
                let (tree, counts) = query.poll(Duration::from_millis(wait_ms.into()), read)?;
                stats = Some(counts);
                Some(tree)
            } else {
                Some(read()?)
            }
        } else {
            None
        };

        if wait_ms > 0 {
            // Never attach pre-wait pixels to a post-wait element. Re-check
            // the window as it may have closed or moved while polling.
            capture_start = include_screenshot.then(|| self.begin_capture(scope));
            observation = self.desktop(&session, capture_display)?;
            target_window = current_window(&observation.windows, window_id.as_ref())?;
        }
        if display_metadata && !capture_display {
            let topology = self
                .broker
                .display_topology(&session)
                .map_err(|e| tool_broker_error(&e))?;
            observation.screens.clone_from(&topology.displays);
            observation.display_topology = Some(topology);
        }
        if scope == CaptureScope::Window {
            let target =
                target_window.ok_or_else(|| invalid("Window capture requires window_id"))?;
            observation.frame =
                Some(self.window_frame(&session, &observation.windows, &target.id)?);
        }
        let output = if let Some(start) = capture_start {
            let frame = observation
                .frame
                .as_ref()
                .ok_or_else(|| tool_error("NO_FRAME", "No primary display frame"))?;
            Some(self.encode_observed_frame(
                &session,
                start,
                frame,
                &observation.windows,
                window_id.as_ref(),
            )?)
        } else {
            None
        };
        let screenshot = observation.frame.as_ref().map(|value| {
            if let Some(encoded) = &output {
                return encoded.metadata.clone();
            }
            let mut metadata = json!({
                "width": value.width,
                "height": value.height,
                "format": "bgra8",
                "coordinate_space": value.coordinate_space,
                "frame_id": value.frame_id,
                "display_id": value.display_id,
                "desktop_origin": value.desktop_origin,
                "topology_generation": value.topology_generation,
                "pixel_format": value.pixel_format,
                "stride": value.stride,
                "dpi": value.dpi,
                "scale": value.scale,
                "pixel_to_desktop_scale": value.pixel_to_desktop_scale,
                "captured_at": value.captured_at,
                "stale_topology": value.stale_topology,
                "capture_scope": scope,
            });
            if scope == CaptureScope::Window {
                metadata["capture_window_id"] = json!(window_id);
            }
            metadata
        });
        let mut structured = json!({
            "session_id": session.computer_session_id,
            "windows": observation.windows,
            "target_window": target_window,
            "display": observation.screens,
            "display_topology": observation.display_topology,
            "semantic": semantic_observation,
            "capability_profile": capability_profile,
            "generation": semantic_observation.as_ref().map(|tree| tree.metadata.generation),
            "truncated": semantic_observation.as_ref().is_some_and(|tree| tree.metadata.truncated),
            "screenshot": screenshot,
            "capabilities": {
                "window_enumeration": true,
                "display_metadata": display_metadata,
                "screenshot": screenshot_metadata,
                "semantic_observation": semantic,
                "execution_policy": true,
            },
        });
        if compact {
            compact_elements(&mut structured["semantic"]);
        }
        if let Some(stats) = stats {
            structured["query"] = stats;
        }
        let text = structured.to_string();
        Ok(tool_success_with_image(structured, text, output.as_ref()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn invalid_filters_do_not_start_the_desktop() {
        let server = McpServer::new(PathBuf::from("unused-observation-sidecar"));
        for args in [
            json!({"compact":true}),
            json!({"screenshot_scope":"window","include_screenshot":true}),
            json!({"screenshot_scope":"window","window_id":"w"}),
            json!({"screenshot_scope":"window","window_id":" ","screenshot_metadata":true}),
            json!({"screenshot_scope":"other","include_screenshot":true}),
            json!({"screenshot_scope":null,"include_screenshot":true}),
            json!({"window_id":"w","query":{"role":"AXButton"}}),
            json!({"semantic":true,"window_id":"w","query":{}}),
            json!({"semantic":true,"window_id":"w","query":{"text":"   "}}),
            json!({"semantic":true,"window_id":"w","query":{"actionable_only":"false"}}),
            json!({"semantic":true,"window_id":"w","query":{"role":"a".repeat(257)}}),
            json!({"semantic":true,"window_id":"w","wait_ms":500}),
            json!({"semantic":true,"window_id":"w","query":{"text":"OK"},"wait_ms":10001}),
        ] {
            let result = server.observe(args);
            assert_eq!(
                result["structuredContent"]["error"]["code"],
                "INVALID_ARGUMENTS"
            );
        }
    }
}
