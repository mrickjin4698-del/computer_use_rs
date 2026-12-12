//! Standalone MCP adapter for the Alice Computer sidecar.
//!
//! This process owns one Host Broker and one broker session. It exposes only
//! policy-shaped computer tools over MCP stdio. Native runtime, WinNative,
//! UIA, and Windows implementation details stay behind the sidecar boundary.

mod batch;
mod browser;
mod browser_desktop;
mod capture;
mod observe;
mod stdio;

use alice_computer_use_broker::{
    BrokerError, BrokerExecutionBatchContext, BrokerExecutionRequest, BrokerSessionRef,
    ComputerApprovalProfile, ComputerExecutionBroker, ComputerRequestOwner,
};
use alice_computer_use_core::{
    CaptureFrameMetadata, ComputerAction, ComputerExecutionIntent, ComputerExecutionMode,
    ComputerExecutionOutcome, ComputerExecutionRequest, ComputerExecutionStrategy,
    ComputerFallbackPolicy, ComputerPointerAction, Coordinate, CoordinateSpace, ElementId,
    MouseButton, Point, SemanticAction, SemanticObservationLimits, Size, WindowId,
};
#[cfg(windows)]
use alice_computer_use_runtime::WinNativeBackend;
use alice_computer_use_sidecar_client::{
    ComputerHostService, ComputerHostServiceConfig, ComputerHostServiceState,
};
use capture::{CaptureBinding, CaptureScope, EncodedFrame};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::{
    env, io,
    path::PathBuf,
    process,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::Duration,
};

const SERVER_NAME: &str = "alice-computer-mcp";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    jsonrpc: String,
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Option<Value>,
}

struct McpServer {
    broker: ComputerExecutionBroker,
    browser: alice_computer_use_broker::browser::BrowserBroker,
    owner: ComputerRequestOwner,
    session: Mutex<Option<BrokerSessionRef>>,
    next_request: AtomicU64,
    last_capture: Mutex<Option<CaptureBinding>>,
    profile: ComputerApprovalProfile,
}

#[derive(Debug)]
enum ComputerUseStep {
    Actions(Vec<ComputerAction>),
    Wait(Duration),
    Screenshot,
}

impl McpServer {
    fn new(sidecar_path: PathBuf) -> Self {
        let timeout = env::var("ALICE_COMPUTER_MCP_TIMEOUT_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .map(Duration::from_millis)
            .unwrap_or_else(|| Duration::from_secs(30));
        let host = ComputerHostService::new(ComputerHostServiceConfig::new(sidecar_path, timeout));
        let broker = ComputerExecutionBroker::new(host);
        let owner = ComputerRequestOwner::new(
            "mcp-process",
            "mcp-process",
            "mcp-session",
            "mcp-session",
            None,
        );
        let profile = mcp_execution_profile();
        Self {
            broker,
            browser: alice_computer_use_broker::browser::BrowserBroker::new(profile),
            owner,
            session: Mutex::new(None),
            next_request: AtomicU64::new(1),
            last_capture: Mutex::new(None),
            profile,
        }
    }

    /// Keep MCP stdio alive even when desktop/Accessibility startup is
    /// temporarily unavailable. The first operation that needs a session
    /// retries the Host boundary and returns the concrete broker error.
    fn session(&self) -> Result<BrokerSessionRef, Value> {
        let mut session = self.session.lock().expect("MCP session poisoned");
        if let Some(reference) = session.as_ref() {
            let status = self.broker.status();
            if status.state == ComputerHostServiceState::Ready
                && status.generation == reference.generation
            {
                return Ok(reference.clone());
            }
        }
        let reference = if session.is_some() {
            // A dead/replaced sidecar invalidates every old session. Recovery
            // is read-only and creates a new logical session; no action is
            // ever retried or replayed across the lifecycle boundary.
            self.broker.recover_read_only(self.owner.clone())
        } else {
            self.broker.open_session(self.owner.clone())
        };
        match reference {
            Ok(reference) => {
                *session = Some(reference.clone());
                Ok(reference)
            }
            Err(error) => Err(tool_broker_error(&error)),
        }
    }

    fn handle(&self, request: JsonRpcRequest) -> Option<Value> {
        if request.jsonrpc != "2.0"
            || request
                .id
                .as_ref()
                .is_some_and(|id| !(id.is_string() || id.is_i64() || id.is_u64()))
        {
            return Some(stdio::invalid_request());
        }
        // Notifications, including id-less tools/call, must never execute input.
        let id = request.id?;
        let result = match request.method.as_str() {
            "initialize" => Ok(initialize_result(request.params.as_ref())),
            "notifications/initialized" => Ok(json!({})),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tool_definitions() })),
            "tools/call" => self.handle_tool_call(request.params.unwrap_or_else(|| json!({}))),
            _ => Err(json_rpc_error(
                -32601,
                format!("method not found: {}", request.method),
            )),
        };
        // Move (potentially multi-megabyte) image content into the envelope.
        let mut response = json!({ "jsonrpc": "2.0", "id": id });
        match result {
            Ok(result) => response["result"] = result,
            Err(error) => response["error"] = error,
        }
        Some(response)
    }

    fn handle_tool_call(&self, mut params: Value) -> Result<Value, Value> {
        let object = params
            .as_object_mut()
            .ok_or_else(|| json_rpc_error(-32602, "tools/call params must be an object"))?;
        if object
            .keys()
            .any(|key| !matches!(key.as_str(), "name" | "arguments" | "_meta"))
        {
            return Err(json_rpc_error(
                -32602,
                "place all tool arguments inside params.arguments",
            ));
        }
        let arguments = object.remove("arguments").unwrap_or_else(|| json!({}));
        if !arguments.is_object() {
            return Err(json_rpc_error(-32602, "tool arguments must be an object"));
        }
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| json_rpc_error(-32602, "tools/call requires a tool name"))?;
        let definition = tool_definitions()
            .iter()
            .find(|t| t["name"] == name)
            .ok_or_else(|| json_rpc_error(-32602, "unknown computer tool"))?;
        if let Err(error) = check_argument_keys(&definition["inputSchema"], &arguments) {
            return Ok(error);
        }
        match name {
            "computer_health" => Ok(self.health()),
            "computer_observe" => Ok(self.observe(arguments)),
            "computer_execute" => Ok(self.execute(arguments)),
            "computer_use" => Ok(self.computer_use(arguments)),
            "computer_screenshot" => Ok(self.screenshot(arguments)),
            "computer_validate" => Ok(self.validate(arguments)),
            "browser_desktop" => Ok(self.browser_desktop(arguments)),
            _ => Ok(self.browser_tool(name, arguments)),
        }
    }

    fn health(&self) -> Value {
        match self.broker.health() {
            Ok(health) => tool_success(
                json!({
                    "ready": health.ready,
                    "initialized": health.initialized,
                    "session_count": health.session_count,
                    "sidecar_pid": health.pid,
                    "input_monitor_available": self.broker.input_activity_monitor_available(),
                    "background_only_supported": health.background_only_supported,
                    "window_capture_supported": health.window_capture_supported,
                    "approval_profile": self.profile,
                    "session_open": self
                        .session
                        .lock()
                        .expect("MCP session poisoned")
                        .is_some(),
                    "security": health.security,
                    "desktop": health.desktop,
                }),
                "computer sidecar is healthy",
            ),
            Err(error) => tool_broker_error(&error),
        }
    }

    fn execute(&self, arguments: Value) -> Value {
        let args = match ObjectArgs::new(arguments) {
            Ok(args) => args,
            Err(error) => return error,
        };
        let intent = match args.object("intent") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let operation = match string_field(intent, "operation") {
            Ok(value) => value,
            Err(error) => return error,
        };
        let strategy = match args.strategy() {
            Ok(value) => value,
            Err(error) => return error,
        };
        let fallback_policy = match args.fallback_policy() {
            Ok(value) => value,
            Err(error) => return error,
        };
        let execution_mode = match args.execution_mode() {
            Ok(value) => value,
            Err(error) => return error,
        };
        let intent = match operation.as_str() {
            "open_files" | "drop_files" => match file_intent(intent, &operation) {
                Ok(intent) => intent,
                Err(error) => return error,
            },
            "focus_window" => {
                let target_window_id = match string_field(intent, "target_window_id") {
                    Ok(value) => WindowId::new(value),
                    Err(error) => return error,
                };
                ComputerExecutionIntent::Pixel {
                    action: ComputerAction::FocusWindow {
                        window_id: target_window_id.clone(),
                    },
                    target_window_id: Some(target_window_id),
                    target_application: None,
                }
            }
            "focus" | "invoke" | "set_value" | "toggle" | "select" | "expand" | "collapse"
            | "set_range_value" | "scroll_into_view" => {
                let element_id = match string_field(intent, "element_id") {
                    Ok(value) => ElementId::new(value),
                    Err(error) => return error,
                };
                let action = match operation.as_str() {
                    "focus" => SemanticAction::Focus { element_id },
                    "invoke" => SemanticAction::Invoke { element_id },
                    "set_value" => {
                        let value = match string_field(intent, "value") {
                            Ok(value) => value,
                            Err(error) => return error,
                        };
                        SemanticAction::SetValue { element_id, value }
                    }
                    "toggle" => SemanticAction::Toggle { element_id },
                    "select" => SemanticAction::Select { element_id },
                    "expand" => SemanticAction::Expand { element_id },
                    "collapse" => SemanticAction::Collapse { element_id },
                    "set_range_value" => {
                        let value = match number_field(intent, "value") {
                            Ok(value) => value,
                            Err(error) => return error,
                        };
                        SemanticAction::SetRangeValue { element_id, value }
                    }
                    "scroll_into_view" => SemanticAction::ScrollIntoView { element_id },
                    _ => unreachable!(),
                };
                ComputerExecutionIntent::Semantic(action)
            }
            "mouse_down" | "mouse_up" | "middle_click" | "triple_click" | "modifier_click"
            | "key_down" | "key_up" | "hold_key" => {
                let target_window_id = match string_field(intent, "target_window_id") {
                    Ok(value) => WindowId::new(value),
                    Err(error) => return error,
                };
                let at = if matches!(
                    operation.as_str(),
                    "mouse_down" | "mouse_up" | "middle_click" | "triple_click" | "modifier_click"
                ) {
                    match coordinate_field(intent, "at") {
                        Ok(value) => Some(value),
                        Err(error) => return error,
                    }
                } else {
                    None
                };
                let action = match operation.as_str() {
                    "mouse_down" => ComputerAction::MouseDown {
                        button: match mouse_button_field(intent, "button") {
                            Ok(value) => value,
                            Err(error) => return error,
                        },
                        at: at.expect("mouse_down coordinate was admitted"),
                        target: Some(target_window_id.clone()),
                    },
                    "mouse_up" => ComputerAction::MouseUp {
                        button: match mouse_button_field(intent, "button") {
                            Ok(value) => value,
                            Err(error) => return error,
                        },
                        at: at.expect("mouse_up coordinate was admitted"),
                        target: Some(target_window_id.clone()),
                    },
                    "middle_click" => ComputerAction::MiddleClick {
                        at: at.expect("middle_click coordinate was admitted"),
                        target: Some(target_window_id.clone()),
                    },
                    "triple_click" => ComputerAction::TripleClick {
                        at: at.expect("triple_click coordinate was admitted"),
                        target: Some(target_window_id.clone()),
                    },
                    "modifier_click" => ComputerAction::ModifierClick {
                        modifier: match string_field(intent, "modifier") {
                            Ok(value) => value,
                            Err(error) => return error,
                        },
                        button: match mouse_button_field(intent, "button") {
                            Ok(value) => value,
                            Err(error) => return error,
                        },
                        at: at.expect("modifier_click coordinate was admitted"),
                        target: Some(target_window_id.clone()),
                    },
                    "key_down" => ComputerAction::KeyDown {
                        key: match string_field(intent, "key") {
                            Ok(value) => value,
                            Err(error) => return error,
                        },
                        target: Some(target_window_id.clone()),
                    },
                    "key_up" => ComputerAction::KeyUp {
                        key: match string_field(intent, "key") {
                            Ok(value) => value,
                            Err(error) => return error,
                        },
                        target: Some(target_window_id.clone()),
                    },
                    "hold_key" => ComputerAction::HoldKey {
                        key: match string_field(intent, "key") {
                            Ok(value) => value,
                            Err(error) => return error,
                        },
                        duration_ms: match number_u32_field(intent, "duration_ms") {
                            Ok(value) => value,
                            Err(error) => return error,
                        },
                        target: Some(target_window_id.clone()),
                    },
                    _ => unreachable!(),
                };
                ComputerExecutionIntent::Pixel {
                    action,
                    target_window_id: Some(target_window_id),
                    target_application: None,
                }
            }
            _ => return tool_error("INVALID_ARGUMENTS", "unsupported intent.operation"),
        };
        let request = ComputerExecutionRequest {
            intent,
            strategy,
            fallback_policy,
            execution_mode,
        };
        if let Err(error) = request.validate_file_delivery() {
            return tool_error("INVALID_ARGUMENTS", error.to_string());
        }
        if let Err(error) = check_execution_mode(&request) {
            return error;
        }
        if matches!(request.intent, ComputerExecutionIntent::Semantic(_))
            && args.value["intent"].get("target_window_id").is_some()
        {
            return tool_error(
                "INVALID_ARGUMENTS",
                "Semantic actions use element_id. Check its window with computer_validate first.",
            );
        }
        let _ = self.take_capture(None);
        let session = match self.session() {
            Ok(session) => session,
            Err(error) => return error,
        };
        let request_id = format!("mcp-{}", self.next_request.fetch_add(1, Ordering::Relaxed));
        let lease = match self.broker.acquire_desktop_lease(&session) {
            Ok(lease) => lease,
            Err(error) => return tool_broker_error(&error),
        };
        // This stdio adapter has no interactive approval-resume channel. Keep
        // the local MCP test path functional by resolving the approval profile
        // to Autonomous by default; ALICE_COMPUTER_MCP_REQUIRE_APPROVAL=1
        // restores the host approval profile when this adapter is deployed in
        // a guarded environment. Capability, foreground, lease, input-monitor,
        // and security gates remain enforced in either mode.
        let result = self.broker.execute_with_profile(
            BrokerExecutionRequest {
                request_id: request_id.clone(),
                session,
                lease: lease.clone(),
                execution: request,
            },
            self.profile,
        );
        if matches!(result, Err(BrokerError::ApprovalRequired { .. })) {
            self.broker.discard_approval_context(&request_id);
        }
        let _ = self.broker.release_desktop_lease(&lease);
        match result {
            Ok(result) => execution_tool_result(result, execution_mode),
            Err(error) => tool_broker_error(&error),
        }
    }

    fn screenshot(&self, arguments: Value) -> Value {
        let result = ObjectArgs::new(arguments).and_then(|args| {
            let selector = |key| {
                args.value
                    .get(key)
                    .map(|value| {
                        value
                            .as_str()
                            .filter(|id| !id.trim().is_empty())
                            .ok_or_else(|| {
                                tool_error(
                                    "INVALID_ARGUMENTS",
                                    format!("{key} must be a non-empty string"),
                                )
                            })
                    })
                    .transpose()
            };
            match (selector("screen_id")?, selector("window_id")?) {
                (Some(_), Some(_)) => Err(tool_error(
                    "INVALID_ARGUMENTS",
                    "Choose either window_id or screen_id",
                )),
                (None, Some(id)) => {
                    self.capture_encoded_window(&self.session()?, &WindowId::new(id))
                }
                (screen, None) => {
                    self.capture_encoded_frame(&self.session()?, screen.map(Into::into), None)
                }
            }
        });
        match result {
            Ok(output) => tool_success_with_image(
                json!({ "metadata": output.metadata }),
                output.metadata.to_string(),
                Some(&output),
            ),
            Err(error) => error,
        }
    }

    /// Rebind only after a bounded action that can change the foreground
    /// application.  The lease and logical session remain the same, but the
    /// window/capability snapshot is refreshed so the next action cannot be
    /// sent through a stale top-level window id.
    fn rebind_batch_context(
        &self,
        session: &BrokerSessionRef,
        lease: &alice_computer_use_broker::DesktopLeaseRef,
        requested_target: Option<WindowId>,
        probe_capability: bool,
        previous_target: Option<&WindowId>,
        execution_mode: ComputerExecutionMode,
    ) -> Result<BrokerExecutionBatchContext, Value> {
        const REBIND_ATTEMPTS: usize = 5;
        const REBIND_DELAY: Duration = Duration::from_millis(40);
        for attempt in 0..REBIND_ATTEMPTS {
            match self.broker.prepare_execution_batch(
                session,
                lease,
                requested_target.clone(),
                false,
                background_execution_enabled(execution_mode),
            ) {
                Ok(context)
                    if requested_target.is_some()
                        || context.target_window_id().as_ref() != previous_target
                        || attempt + 1 == REBIND_ATTEMPTS =>
                {
                    if probe_capability {
                        return self
                            .broker
                            .prepare_execution_batch(
                                session,
                                lease,
                                requested_target.clone(),
                                true,
                                background_execution_enabled(execution_mode),
                            )
                            .map_err(|error| tool_broker_error(&error));
                    }
                    return Ok(context);
                }
                Ok(_) => std::thread::sleep(REBIND_DELAY),
                Err(error) if attempt + 1 < REBIND_ATTEMPTS => {
                    std::thread::sleep(REBIND_DELAY);
                    if requested_target.is_some() {
                        return Err(tool_broker_error(&error));
                    }
                }
                Err(error) => return Err(tool_broker_error(&error)),
            }
        }
        unreachable!("rebind attempts always return or sleep")
    }

    fn computer_use_output(
        &self,
        results: Vec<Value>,
        frame: Option<&CaptureFrameMetadata>,
        target_id: Option<WindowId>,
        output: Option<EncodedFrame>,
    ) -> Value {
        let metadata = output.as_ref().map(|output| &output.metadata);
        let structured = json!({
            "actions": results,
            "screenshot": metadata,
            "coordinate_frame_id": frame.as_ref().map(|frame| frame.frame_id.clone()),
            "result_frame_id": metadata.map(|metadata| &metadata["frame_id"]),
            "window_id": target_id,
        });
        let text = structured.to_string();
        tool_success_with_image(structured, text, output.as_ref())
    }

    fn capture_current_frame(
        &self,
        session: &BrokerSessionRef,
    ) -> Result<CaptureFrameMetadata, Value> {
        self.broker
            .capture_frame(session, None)
            .map_err(|error| tool_broker_error(&error))
    }

    fn validate(&self, arguments: Value) -> Value {
        let args = match ObjectArgs::new(arguments) {
            Ok(args) => args,
            Err(error) => return error,
        };
        let element_id = match args.optional_string("element_id") {
            Ok(value) => value.map(ElementId::new),
            Err(error) => return error,
        };
        let window_id = match args.optional_string("window_id") {
            Ok(value) => value.map(WindowId::new),
            Err(error) => return error,
        };
        if element_id.is_none() && window_id.is_none() {
            return tool_error("INVALID_ARGUMENTS", "element_id or window_id is required");
        }
        let session = match self.session() {
            Ok(session) => session,
            Err(error) => return error,
        };
        if let Some(id) = &window_id {
            match self.broker.window_list(&session) {
                Ok(windows) if windows.iter().any(|window| &window.id == id) => {}
                Ok(_) => return tool_error("INVALID_WINDOW", "window is not current"),
                Err(error) => return tool_broker_error(&error),
            }
        }
        if let Some(element_id) = element_id {
            if let Err(error) = self.broker.validate_element(&session, &element_id) {
                return tool_broker_error(&error);
            }
            if let Some(id) = &window_id {
                match self.broker.resolve_element_window(&session, &element_id) {
                    Ok(owner) if &owner == id => {}
                    Ok(_) => {
                        return tool_error(
                            "WINDOW_MISMATCH",
                            "element does not belong to window_id",
                        )
                    }
                    Err(error) => return tool_broker_error(&error),
                }
            }
            tool_success(
                json!({ "valid": true, "element_id": element_id }),
                "element is current",
            )
        } else {
            tool_success(json!({ "valid": true }), "window is current")
        }
    }

    fn shutdown(&self) {
        let _ = self.broker.shutdown();
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct ObjectArgs {
    value: Map<String, Value>,
}

impl ObjectArgs {
    fn new(value: Value) -> Result<Self, Value> {
        match value {
            Value::Object(value) => Ok(Self { value }),
            _ => Err(tool_error(
                "INVALID_ARGUMENTS",
                "tool arguments must be an object",
            )),
        }
    }

    fn object(&self, name: &str) -> Result<&Map<String, Value>, Value> {
        self.value
            .get(name)
            .and_then(Value::as_object)
            .ok_or_else(|| tool_error("INVALID_ARGUMENTS", format!("{name} must be an object")))
    }

    fn optional_string(&self, name: &str) -> Result<Option<String>, Value> {
        match self.value.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => {
                value.as_str().map(str::to_owned).map(Some).ok_or_else(|| {
                    tool_error("INVALID_ARGUMENTS", format!("{name} must be a string"))
                })
            }
        }
    }

    fn array(&self, name: &str) -> Result<&Vec<Value>, Value> {
        self.value
            .get(name)
            .and_then(Value::as_array)
            .ok_or_else(|| tool_error("INVALID_ARGUMENTS", format!("{name} must be an array")))
    }

    fn boolean(&self, name: &str, default: bool) -> Result<bool, Value> {
        match self.value.get(name) {
            None => Ok(default),
            Some(value) => value
                .as_bool()
                .ok_or_else(|| tool_error("INVALID_ARGUMENTS", format!("{name} must be boolean"))),
        }
    }

    fn u32(&self, name: &str, default: u32) -> Result<u32, Value> {
        match self.value.get(name) {
            None => Ok(default),
            Some(value) => value
                .as_u64()
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(|| tool_error("INVALID_ARGUMENTS", format!("{name} must be uint32"))),
        }
    }

    fn limits(&self) -> Result<SemanticObservationLimits, Value> {
        Ok(SemanticObservationLimits {
            // Keep the default semantic snapshot small enough for an agent
            // turn; callers can request a larger bounded view when the target
            // is not present in the compact tree.
            max_depth: self.u32("max_depth", 6)?,
            max_elements: self.u32("max_elements", 256)?,
        }
        .bounded())
    }

    fn strategy(&self) -> Result<ComputerExecutionStrategy, Value> {
        match self
            .value
            .get("strategy")
            .map_or(Some("prefer_semantic"), Value::as_str)
            .ok_or_else(|| tool_error("INVALID_ARGUMENTS", "strategy must be a string"))?
        {
            "semantic_only" => Ok(ComputerExecutionStrategy::SemanticOnly),
            "pixel_only" => Ok(ComputerExecutionStrategy::PixelOnly),
            "prefer_semantic" => Ok(ComputerExecutionStrategy::PreferSemantic),
            "prefer_pixel" => Ok(ComputerExecutionStrategy::PreferPixel),
            value => Err(tool_error(
                "INVALID_ARGUMENTS",
                format!("unsupported strategy: {value}"),
            )),
        }
    }

    fn fallback_policy(&self) -> Result<ComputerFallbackPolicy, Value> {
        match self
            .value
            .get("fallback_policy")
            .map_or(Some("deny"), Value::as_str)
            .ok_or_else(|| tool_error("INVALID_ARGUMENTS", "fallback_policy must be a string"))?
        {
            "allow" => Ok(ComputerFallbackPolicy::Allow),
            "deny" => Ok(ComputerFallbackPolicy::Deny),
            "require_explicit" => Ok(ComputerFallbackPolicy::RequireExplicit),
            value => Err(tool_error(
                "INVALID_ARGUMENTS",
                format!("unsupported fallback_policy: {value}"),
            )),
        }
    }

    fn execution_mode(&self) -> Result<ComputerExecutionMode, Value> {
        let mode = match self.value.get("execution_mode") {
            None => "background_preferred",
            Some(value) => value.as_str().ok_or_else(|| {
                tool_error("INVALID_ARGUMENTS", "execution_mode must be a string")
            })?,
        };
        match mode {
            "background_only" => Ok(ComputerExecutionMode::BackgroundOnly),
            "background_preferred" => Ok(ComputerExecutionMode::BackgroundPreferred),
            "takeover_only" => Ok(ComputerExecutionMode::TakeoverOnly),
            value => Err(tool_error(
                "INVALID_ARGUMENTS",
                format!("unsupported execution_mode: {value}"),
            )),
        }
    }
}

fn string_field(object: &Map<String, Value>, name: &str) -> Result<String, Value> {
    object
        .get(name)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| tool_error("INVALID_ARGUMENTS", format!("intent.{name} is required")))
}

fn file_intent(
    intent: &Map<String, Value>,
    operation: &str,
) -> Result<ComputerExecutionIntent, Value> {
    use alice_computer_use_core::FileDestination;
    let invalid = || {
        tool_error(
            "INVALID_ARGUMENTS",
            "Expected a window, 1–32 absolute file paths and x/y only for a drop",
        )
    };
    let window = string_field(intent, "target_window_id")?;
    let files = intent
        .get("files")
        .and_then(Value::as_array)
        .filter(|values| (1..=32).contains(&values.len()))
        .ok_or_else(invalid)?
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(invalid)?;
    let destination = match operation {
        "open_files" if intent.len() == 3 => FileDestination::OpenDocuments,
        "drop_files" if intent.len() == 5 => FileDestination::DropAt(Point {
            x: number_field(intent, "x")?,
            y: number_field(intent, "y")?,
        }),
        _ => return Err(invalid()),
    };
    Ok(ComputerExecutionIntent::Pixel {
        action: ComputerAction::DeliverFiles { files, destination },
        target_window_id: Some(WindowId::new(window)),
        target_application: None,
    })
}

fn number_field(object: &Map<String, Value>, name: &str) -> Result<f64, Value> {
    object
        .get(name)
        .and_then(Value::as_f64)
        .ok_or_else(|| tool_error("INVALID_ARGUMENTS", format!("intent.{name} must be number")))
}

fn number_u32_field(object: &Map<String, Value>, name: &str) -> Result<u32, Value> {
    object
        .get(name)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| tool_error("INVALID_ARGUMENTS", format!("intent.{name} must be uint32")))
}

fn coordinate_field(object: &Map<String, Value>, name: &str) -> Result<Coordinate, Value> {
    object
        .get(name)
        .cloned()
        .ok_or_else(|| tool_error("INVALID_ARGUMENTS", format!("intent.{name} is required")))
        .and_then(|value| {
            serde_json::from_value(value).map_err(|error| {
                tool_error(
                    "INVALID_ARGUMENTS",
                    format!("intent.{name} is not a valid coordinate: {error}"),
                )
            })
        })
}

fn mouse_button_field(object: &Map<String, Value>, name: &str) -> Result<MouseButton, Value> {
    parse_mouse_button(object.get(name)).ok_or_else(|| {
        tool_error(
            "INVALID_ARGUMENTS",
            format!("intent.{name} must be left, right, or middle"),
        )
    })
}

fn parse_mouse_button(value: Option<&Value>) -> Option<MouseButton> {
    let Some(value) = value else {
        return Some(MouseButton::Left);
    };
    match value.as_str()? {
        "left" => Some(MouseButton::Left),
        "right" => Some(MouseButton::Right),
        "middle" => Some(MouseButton::Middle),
        _ => None,
    }
}

fn parse_computer_use_action(
    action: &Value,
    frame: Option<&CaptureFrameMetadata>,
    target: Option<WindowId>,
) -> Result<ComputerUseStep, Value> {
    let object = action
        .as_object()
        .ok_or_else(|| tool_error("INVALID_ACTION", "computer-use action must be an object"))?;
    let kind = object
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| tool_error("INVALID_ACTION", "computer-use action.type is required"))?;
    match kind {
        "wait" => {
            let duration_ms = object
                .get("duration_ms")
                .map(|value| integer_u32_value(value, "duration_ms"))
                .transpose()?
                .unwrap_or(1_000);
            if duration_ms > 10_000 {
                return Err(tool_error("INVALID_ACTION", "duration_ms exceeds 10000"));
            }
            Ok(ComputerUseStep::Wait(Duration::from_millis(
                duration_ms as u64,
            )))
        }
        "screenshot" => Ok(ComputerUseStep::Screenshot),
        "type" => {
            let text = string_value(object, "text")?;
            Ok(ComputerUseStep::Actions(vec![ComputerAction::TypeText {
                text,
                target,
                at: None,
            }]))
        }
        "keypress" => {
            let keys = key_array(object, "keys")?;
            if keys.is_empty() {
                return Err(tool_error(
                    "INVALID_ACTION",
                    "keypress.keys must contain at least one key",
                ));
            }
            let action = if keys.len() == 1 {
                ComputerAction::KeyPress {
                    key: keys.into_iter().next().expect("one key was checked"),
                    target,
                }
            } else {
                ComputerAction::Hotkey { keys, target }
            };
            Ok(ComputerUseStep::Actions(vec![action]))
        }
        "click" => {
            let coordinate = screenshot_coordinate(object, frame)?;
            let button = mouse_button_value(object, "button")?;
            let keys = key_array(object, "keys")?;
            let action = if keys.is_empty() {
                match button {
                    MouseButton::Left => ComputerAction::Click { at: coordinate },
                    MouseButton::Right => ComputerAction::RightClick { at: coordinate },
                    MouseButton::Middle => ComputerAction::MiddleClick {
                        at: coordinate,
                        target: target.clone(),
                    },
                }
            } else {
                ComputerAction::ModifiedPointer {
                    action: ComputerPointerAction::Click {
                        at: coordinate,
                        button,
                        clicks: 1,
                    },
                    modifiers: keys,
                }
            };
            Ok(ComputerUseStep::Actions(vec![action]))
        }
        "double_click" => {
            let coordinate = screenshot_coordinate(object, frame)?;
            let button = mouse_button_value(object, "button")?;
            let keys = key_array(object, "keys")?;
            if keys.is_empty() && button != MouseButton::Left {
                return Err(tool_error(
                    "UNSUPPORTED_ACTION",
                    "double_click without modifiers supports the left button only",
                ));
            }
            let action = if keys.is_empty() {
                ComputerAction::DoubleClick { at: coordinate }
            } else {
                ComputerAction::ModifiedPointer {
                    action: ComputerPointerAction::Click {
                        at: coordinate,
                        button,
                        clicks: 2,
                    },
                    modifiers: keys,
                }
            };
            Ok(ComputerUseStep::Actions(vec![action]))
        }
        "move" => {
            let coordinate = screenshot_coordinate(object, frame)?;
            let keys = key_array(object, "keys")?;
            let action = if keys.is_empty() {
                ComputerAction::MovePointer { to: coordinate }
            } else {
                ComputerAction::ModifiedPointer {
                    action: ComputerPointerAction::Move { to: coordinate },
                    modifiers: keys,
                }
            };
            Ok(ComputerUseStep::Actions(vec![action]))
        }
        "scroll" => {
            let coordinate = screenshot_coordinate(object, frame)?;
            let scroll_x = integer_i32_value(
                object
                    .get("scroll_x")
                    .ok_or_else(|| tool_error("INVALID_ACTION", "scroll.scroll_x is required"))?,
                "scroll_x",
            )?;
            let scroll_y = integer_i32_value(
                object
                    .get("scroll_y")
                    .ok_or_else(|| tool_error("INVALID_ACTION", "scroll.scroll_y is required"))?,
                "scroll_y",
            )?;
            if scroll_x == 0 && scroll_y == 0 {
                return Err(tool_error(
                    "INVALID_ACTION",
                    "scroll must move at least one axis",
                ));
            }
            let keys = key_array(object, "keys")?;
            let action = if keys.is_empty() && (scroll_x == 0 || scroll_y == 0) {
                let (direction, amount) = if scroll_y != 0 {
                    (
                        if scroll_y < 0 {
                            alice_computer_use_core::ScrollDirection::Up
                        } else {
                            alice_computer_use_core::ScrollDirection::Down
                        },
                        scroll_y.unsigned_abs(),
                    )
                } else {
                    (
                        if scroll_x < 0 {
                            alice_computer_use_core::ScrollDirection::Left
                        } else {
                            alice_computer_use_core::ScrollDirection::Right
                        },
                        scroll_x.unsigned_abs(),
                    )
                };
                ComputerAction::Scroll {
                    at: coordinate,
                    direction,
                    amount,
                }
            } else {
                ComputerAction::ModifiedPointer {
                    action: ComputerPointerAction::Scroll {
                        at: coordinate,
                        delta_x: scroll_x,
                        delta_y: scroll_y,
                    },
                    modifiers: keys,
                }
            };
            Ok(ComputerUseStep::Actions(vec![action]))
        }
        "drag" => {
            let keys = key_array(object, "keys")?;
            let path = object
                .get("path")
                .and_then(Value::as_array)
                .ok_or_else(|| tool_error("INVALID_ACTION", "drag.path is required"))?;
            if path.len() < 2 {
                return Err(tool_error(
                    "INVALID_ACTION",
                    "drag.path must contain at least two points",
                ));
            }
            let path = path
                .iter()
                .map(|point| screenshot_coordinate_value(point, frame))
                .collect::<Result<Vec<_>, _>>()?;
            let button = mouse_button_value(object, "button")?;
            let action = if keys.is_empty() && path.len() == 2 {
                ComputerAction::Drag {
                    from: path[0].clone(),
                    to: path[1].clone(),
                    button,
                }
            } else {
                ComputerAction::ModifiedPointer {
                    action: ComputerPointerAction::Drag { path, button },
                    modifiers: keys,
                }
            };
            Ok(ComputerUseStep::Actions(vec![action]))
        }
        _ => Err(tool_error(
            "UNSUPPORTED_ACTION",
            format!("unsupported computer-use action type: {kind}"),
        )),
    }
}

fn action_requires_frame(action: &Value) -> bool {
    matches!(
        action.get("type").and_then(Value::as_str),
        Some("click" | "double_click" | "scroll" | "drag" | "move")
    )
}

fn batch_execution_request(
    action: ComputerAction,
    target_window: Option<WindowId>,
    target_application: Option<alice_computer_use_core::ApplicationIdentity>,
    global_input_pending: bool,
    execution_mode: ComputerExecutionMode,
) -> ComputerExecutionRequest {
    if cfg!(target_os = "macos") && !global_input_pending {
        if let Some(application) = target_application.filter(|value| value.process_id.is_some()) {
            if application_scoped_input(&action) && !action_changes_foreground(&action) {
                return ComputerExecutionRequest::application(action, application)
                    .with_execution_mode(execution_mode);
            }
        }
    }
    ComputerExecutionRequest::pixel(action, target_window).with_execution_mode(execution_mode)
}

fn background_execution_enabled(mode: ComputerExecutionMode) -> bool {
    mode.uses_native_background()
}

fn clear_window_target(action: ComputerAction) -> ComputerAction {
    match action {
        ComputerAction::TypeText { text, at, .. } => ComputerAction::TypeText {
            text,
            target: None,
            at,
        },
        ComputerAction::KeyPress { key, .. } => ComputerAction::KeyPress { key, target: None },
        ComputerAction::Hotkey { keys, .. } => ComputerAction::Hotkey { keys, target: None },
        ComputerAction::KeyDown { key, .. } => ComputerAction::KeyDown { key, target: None },
        ComputerAction::KeyUp { key, .. } => ComputerAction::KeyUp { key, target: None },
        ComputerAction::HoldKey {
            key, duration_ms, ..
        } => ComputerAction::HoldKey {
            key,
            duration_ms,
            target: None,
        },
        other => other,
    }
}

fn application_scoped_input(action: &ComputerAction) -> bool {
    matches!(
        action,
        ComputerAction::TypeText { at: None, .. }
            | ComputerAction::KeyPress { .. }
            | ComputerAction::Hotkey { .. }
            | ComputerAction::KeyDown { .. }
            | ComputerAction::KeyUp { .. }
            | ComputerAction::HoldKey { .. }
    )
}

fn action_changes_foreground(action: &ComputerAction) -> bool {
    action.is_desktop_shortcut()
}

fn check_execution_mode(request: &ComputerExecutionRequest) -> Result<(), Value> {
    if cfg!(windows)
        && request.execution_mode == ComputerExecutionMode::BackgroundOnly
        && matches!(
            request.intent,
            ComputerExecutionIntent::Semantic(SemanticAction::Focus { .. })
        )
    {
        return Err(tool_error(
            "BACKGROUND_UNAVAILABLE",
            "Windows background actions cannot change keyboard focus",
        ));
    }
    let action = match &request.intent {
        ComputerExecutionIntent::Pixel { action, .. } => Some(action),
        ComputerExecutionIntent::Semantic(_) => None,
    };
    check_background_action(request.execution_mode, action)
}

fn check_background_action(
    mode: ComputerExecutionMode,
    action: Option<&ComputerAction>,
) -> Result<(), Value> {
    if mode == ComputerExecutionMode::BackgroundOnly {
        if !mode.uses_native_background() {
            return Err(tool_error(
                "BACKGROUND_UNAVAILABLE",
                "This backend has no background input provider",
            ));
        }
        if action.is_some_and(|action| {
            if cfg!(windows) {
                !action.is_windows_background_candidate()
            } else {
                !action.is_background_candidate()
            }
        }) {
            return Err(tool_error(
                "BACKGROUND_UNAVAILABLE",
                "This action requires foreground input",
            ));
        }
    }
    Ok(())
}

fn action_opens_transient_overlay(action: &ComputerAction) -> bool {
    let ComputerAction::Hotkey { keys, .. } = action else {
        return false;
    };
    let has = |key: &str| keys.iter().any(|value| value == key);
    has("meta") && has("space")
}

fn action_is_transient_dismissal(action: &ComputerAction) -> bool {
    matches!(
        action,
        ComputerAction::KeyPress { key, .. }
            if key.eq_ignore_ascii_case("escape") || key.eq_ignore_ascii_case("esc")
    ) || matches!(
        action,
        ComputerAction::Hotkey { keys, .. }
            if keys.len() == 1
                && (keys[0].eq_ignore_ascii_case("escape")
                    || keys[0].eq_ignore_ascii_case("esc"))
    )
}

fn action_value_is_transient_dismissal_or_wait(value: &Value) -> bool {
    match value.get("type").and_then(Value::as_str) {
        Some("wait" | "screenshot") => true,
        Some("keypress") => value
            .get("keys")
            .and_then(Value::as_array)
            .is_some_and(|keys| {
                keys.len() == 1
                    && keys[0].as_str().is_some_and(|key| {
                        key.eq_ignore_ascii_case("escape") || key.eq_ignore_ascii_case("esc")
                    })
            }),
        _ => false,
    }
}

fn action_commits_foreground_transition(action: &ComputerAction) -> bool {
    let commits = |key: &String| matches!(key.as_str(), "enter" | "return" | "escape" | "esc");
    match action {
        ComputerAction::KeyPress { key, .. } => commits(key),
        ComputerAction::Hotkey { keys, .. } => keys.iter().any(commits),
        _ => false,
    }
}

fn action_requires_execution(action: &Value) -> bool {
    !matches!(
        action.get("type").and_then(Value::as_str),
        Some("wait" | "screenshot")
    )
}

fn screenshot_coordinate(
    object: &Map<String, Value>,
    frame: Option<&CaptureFrameMetadata>,
) -> Result<Coordinate, Value> {
    let x = number_value(object, "x")?;
    let y = number_value(object, "y")?;
    coordinate_from_xy(
        x,
        y,
        frame.ok_or_else(|| {
            tool_error(
                "INVALID_ACTION",
                "pointer action requires a current screenshot frame",
            )
        })?,
    )
}

fn screenshot_coordinate_value(
    value: &Value,
    frame: Option<&CaptureFrameMetadata>,
) -> Result<Coordinate, Value> {
    if let Some(object) = value.as_object() {
        return screenshot_coordinate(object, frame);
    }
    let pair = value
        .as_array()
        .filter(|pair| pair.len() == 2)
        .ok_or_else(|| {
            tool_error(
                "INVALID_ACTION",
                "drag.path points must be [x, y] pairs or {x, y} objects",
            )
        })?;
    let x = pair[0]
        .as_f64()
        .ok_or_else(|| tool_error("INVALID_ACTION", "drag.path x must be a number"))?;
    let y = pair[1]
        .as_f64()
        .ok_or_else(|| tool_error("INVALID_ACTION", "drag.path y must be a number"))?;
    coordinate_from_xy(
        x,
        y,
        frame.ok_or_else(|| {
            tool_error(
                "INVALID_ACTION",
                "pointer action requires a current screenshot frame",
            )
        })?,
    )
}

fn coordinate_from_xy(x: f64, y: f64, frame: &CaptureFrameMetadata) -> Result<Coordinate, Value> {
    if !x.is_finite()
        || !y.is_finite()
        || x < 0.0
        || y < 0.0
        || x >= frame.width as f64
        || y >= frame.height as f64
    {
        return Err(tool_error(
            "INVALID_COORDINATE",
            format!("point ({x}, {y}) is outside the current screenshot"),
        ));
    }
    Ok(Coordinate {
        space: CoordinateSpace::ScreenshotPixel,
        point: Point { x, y },
        extent: Size {
            width: frame.width as f64,
            height: frame.height as f64,
        },
        dpi: frame.dpi,
        display_id: Some(frame.display_id.clone()),
        frame_id: Some(frame.frame_id.clone()),
    })
}

fn string_value(object: &Map<String, Value>, name: &str) -> Result<String, Value> {
    object
        .get(name)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| tool_error("INVALID_ACTION", format!("{name} must be a string")))
}

fn number_value(object: &Map<String, Value>, name: &str) -> Result<f64, Value> {
    object
        .get(name)
        .and_then(Value::as_f64)
        .ok_or_else(|| tool_error("INVALID_ACTION", format!("{name} must be a number")))
}

fn integer_u32_value(value: &Value, name: &str) -> Result<u32, Value> {
    value
        .as_u64()
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| tool_error("INVALID_ACTION", format!("{name} must be uint32")))
}

fn integer_i32_value(value: &Value, name: &str) -> Result<i32, Value> {
    value
        .as_i64()
        .and_then(|value| i32::try_from(value).ok())
        .ok_or_else(|| tool_error("INVALID_ACTION", format!("{name} must be int32")))
}

fn mouse_button_value(object: &Map<String, Value>, name: &str) -> Result<MouseButton, Value> {
    parse_mouse_button(object.get(name)).ok_or_else(|| {
        tool_error(
            "INVALID_ACTION",
            format!("{name} must be left, right, or middle"),
        )
    })
}

fn key_array(object: &Map<String, Value>, name: &str) -> Result<Vec<String>, Value> {
    let Some(value) = object.get(name) else {
        return Ok(Vec::new());
    };
    let values = value
        .as_array()
        .ok_or_else(|| tool_error("INVALID_ACTION", format!("{name} must be an array")))?;
    values
        .iter()
        .map(|value| {
            let key = value
                .as_str()
                .filter(|key| !key.trim().is_empty())
                .ok_or_else(|| {
                    tool_error(
                        "INVALID_ACTION",
                        format!("{name} must contain non-empty key names"),
                    )
                })?;
            Ok(normalize_key_name(key))
        })
        .collect()
}

fn normalize_key_name(key: &str) -> String {
    match key.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" => "ctrl".into(),
        "alt" | "option" => "alt".into(),
        "cmd" | "command" | "meta" | "win" | "windows" => "meta".into(),
        "arrowleft" => "left".into(),
        "arrowright" => "right".into(),
        "arrowup" => "up".into(),
        "arrowdown" => "down".into(),
        other => other.into(),
    }
}

fn mcp_execution_profile() -> ComputerApprovalProfile {
    approval_profile(
        env::var("ALICE_COMPUTER_MCP_REQUIRE_APPROVAL")
            .ok()
            .as_deref(),
    )
}

fn approval_profile(setting: Option<&str>) -> ComputerApprovalProfile {
    let require_approval = setting.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes"
        )
    });
    if require_approval {
        ComputerApprovalProfile::Conservative
    } else {
        ComputerApprovalProfile::Autonomous
    }
}

fn action_type_name(action: &ComputerAction) -> &'static str {
    match action {
        ComputerAction::Click { .. } => "click",
        ComputerAction::DoubleClick { .. } => "double_click",
        ComputerAction::RightClick { .. } => "click",
        ComputerAction::MovePointer { .. } => "move",
        ComputerAction::Drag { .. } => "drag",
        ComputerAction::DeliverFiles { .. } => "deliver_files",
        ComputerAction::Scroll { .. } => "scroll",
        ComputerAction::TypeText { .. } => "type",
        ComputerAction::KeyPress { .. } | ComputerAction::Hotkey { .. } => "keypress",
        ComputerAction::MiddleClick { .. }
        | ComputerAction::TripleClick { .. }
        | ComputerAction::ModifierClick { .. } => "click",
        ComputerAction::MouseDown { .. }
        | ComputerAction::MouseUp { .. }
        | ComputerAction::KeyDown { .. }
        | ComputerAction::KeyUp { .. }
        | ComputerAction::HoldKey { .. }
        | ComputerAction::FocusWindow { .. } => "legacy",
        ComputerAction::ModifiedPointer { action, .. } => match action {
            ComputerPointerAction::Click { clicks, .. } if *clicks == 2 => "double_click",
            ComputerPointerAction::Click { .. } => "click",
            ComputerPointerAction::Move { .. } => "move",
            ComputerPointerAction::Drag { .. } => "drag",
            ComputerPointerAction::Scroll { .. } => "scroll",
        },
    }
}

fn frame_metadata_json(
    frame: &CaptureFrameMetadata,
    screenshot: &alice_computer_use_core::Screenshot,
    cache_hit: bool,
    encode_micros: u128,
) -> Value {
    json!({
        "width": screenshot.metadata.width,
        "height": screenshot.metadata.height,
        "format": screenshot.metadata.mime_type,
        "coordinate_space": screenshot.metadata.coordinate_space,
        "frame_id": screenshot.metadata.frame_id,
        "display_id": screenshot.metadata.display_id,
        "desktop_origin": screenshot.metadata.desktop_origin,
        "dpi": screenshot.metadata.dpi,
        "scale": screenshot.metadata.scale,
        "pixel_to_desktop_scale": screenshot.metadata.pixel_to_desktop_scale,
        "captured_at": screenshot.metadata.captured_at,
        "bytes": screenshot.bytes.len(),
        "encode_cache_hit": cache_hit,
        "encode_micros": encode_micros,
        "topology_generation": frame.topology_generation,
        "pixel_format": frame.pixel_format,
        "stride": frame.stride,
        "stale_topology": frame.stale_topology,
    })
}

fn tool_error_message(error: Value) -> String {
    error
        .pointer("/structuredContent/error/message")
        .and_then(Value::as_str)
        .unwrap_or("invalid computer-use action")
        .to_owned()
}

fn initialize_result(params: Option<&Value>) -> Value {
    let requested = params.and_then(|p| p["protocolVersion"].as_str());
    let protocol = match requested {
        Some("2024-11-05") | None => "2024-11-05",
        Some("2025-06-18") => "2025-06-18",
        _ => "2025-11-25",
    };
    json!({
        "protocolVersion": protocol,
        "capabilities": {
            "tools": { "listChanged": false },
            // Protocol support only. The sidecar reports platform support via health.
            "experimental": { "alice/windowCapture": {} }
        },
        "serverInfo": { "name": SERVER_NAME, "version": SERVER_VERSION },
    })
}

/// Use the same key sets advertised by tools/list. A misspelled capture_id
/// or execution_mode must not silently turn into an unbound/default action.
fn check_argument_keys(schema: &Value, input: &Value) -> Result<(), Value> {
    // Drag points accept either an [x,y] pair or a closed {x,y} object.
    if let Some(variants) = schema["anyOf"].as_array() {
        if let Some(variant) = variants.iter().find(|variant| {
            (input.is_object() && variant["type"] == "object")
                || (input.is_array() && variant["type"] == "array")
        }) {
            return check_argument_keys(variant, input);
        }
    }
    if let Some(fields) = input
        .as_object()
        .filter(|_| schema["additionalProperties"] == false)
    {
        for (key, value) in fields {
            let Some(child) = schema["properties"].get(key) else {
                let message = if key == "frame_id" || key == "capture_id" {
                    "Use capture_id at the top level of computer_use for one pointer action"
                } else {
                    "Unknown argument. Check the input schema in tools/list."
                };
                return Err(tool_error("INVALID_ARGUMENTS", message));
            };
            check_argument_keys(child, value)?;
        }
    } else if let (Some(items), Some(values)) = (schema.get("items"), input.as_array()) {
        for value in values {
            check_argument_keys(items, value)?;
        }
    }
    Ok(())
}

fn tool_definitions() -> &'static [Value] {
    static TOOLS: std::sync::OnceLock<Vec<Value>> = std::sync::OnceLock::new();
    TOOLS.get_or_init(build_tool_definitions)
}

fn build_tool_definitions() -> Vec<Value> {
    let actions = json!({
        "type": "array",
        "minItems": 1,
        "maxItems": 64,
        "items": {
            "type": "object",
            "required": ["type"],
            "properties": {
                "type": {
                    "type": "string",
                    "enum": ["click", "double_click", "scroll", "type", "wait", "keypress", "drag", "move", "screenshot"]
                },
                "x": { "type": "number" },
                "y": { "type": "number" },
                "button": { "type": "string", "enum": ["left", "right", "middle"], "default": "left" },
                "keys": { "type": "array", "items": { "type": "string", "minLength": 1 } },
                "text": { "type": "string" },
                "scroll_x": { "type": "integer" },
                "scroll_y": { "type": "integer" },
                "duration_ms": { "type": "integer", "minimum": 0, "maximum": 10000 },
                "path": {
                    "type": "array",
                    "minItems": 2,
                    "items": {
                        "anyOf": [
                            {
                                "type": "object",
                                "required": ["x", "y"],
                                "properties": {
                                    "x": { "type": "number" },
                                    "y": { "type": "number" }
                                },
                                "additionalProperties": false
                            },
                            {
                                "type": "array",
                                "minItems": 2,
                                "maxItems": 2,
                                "items": { "type": "number" }
                            }
                        ]
                    }
                }
            },
            "additionalProperties": false
        }
    });
    let mut tools = vec![
        tool_definition(
            "computer_health",
            "Read sidecar health and adapter session status.",
            json!({ "type": "object", "additionalProperties": false }),
        ),
        tool_definition(
            "computer_observe",
            "Enumerate windows and optionally inspect a semantic tree. Screenshots include the whole primary display unless screenshot_scope is window.",
            json!({
                "type": "object",
                "properties": {
                    "window_id": { "type": "string", "description": "Opaque session-scoped window id." },
                    "semantic": { "type": "boolean", "default": false },
                    "compact": { "type": "boolean", "default": false, "description": "With semantic=true, omit null element fields, child_ids and unsupported capabilities. Keep parent_id, IDs, state and bounds." },
                    "query": {
                        "type": "object", "additionalProperties": false, "minProperties": 1,
                        "description": "With semantic=true, return matching elements only within the bounded tree. All filters must match. Inspect query.matched_count and truncated before acting.",
                        "properties": {
                            "role": { "type": "string", "minLength": 1, "maxLength": 256, "description": "Exact role, case-insensitive." },
                            "text": { "type": "string", "minLength": 1, "maxLength": 256, "description": "Case-insensitive substring of name, text_summary or value_summary." },
                            "actionable_only": { "type": "boolean", "description": "Require an enabled, onscreen element with a semantic action or focus support." }
                        }
                    },
                    "wait_ms": { "type": "integer", "minimum": 0, "maximum": 10000, "description": "With query, poll for a match within this budget. Default one read. Timeout returns an empty result and query.timed_out=true." },
                    "capabilities": { "type": "boolean", "default": false, "description": "Read-only application capability profile for the scoped window." },
                    "display_metadata": { "type": "boolean", "default": false, "description": "List displays, their geometry and topology without taking a screenshot." },
                    "screenshot_scope": { "type": "string", "enum": ["display","window"], "default": "display", "description": "Window scope requires window_id and a screenshot request. Capture only that window even when covered, subject to OS support." },
                    "screenshot_metadata": { "type": "boolean", "default": false, "description": "Capture frame metadata without encoding a PNG." },
                    "include_screenshot": { "type": "boolean", "default": false, "description": "Return a PNG with metadata and a one-use capture_id when a target exists." },
                    "max_depth": { "type": "integer", "minimum": 1, "maximum": 64, "default": 6 },
                    "max_elements": { "type": "integer", "minimum": 1, "maximum": 4096, "default": 256 }
                },
                "additionalProperties": false
            }),
        ),
        tool_definition(
            "computer_execute",
            "Execute one explicit semantic or pixel/input action. Local MCP defaults to autonomous execution because stdio has no approval-resume channel; set ALICE_COMPUTER_MCP_REQUIRE_APPROVAL=1 to restore approvals.",
            json!({
                "type": "object",
                "required": ["intent"],
                "properties": {
                    "intent": {
                        "type": "object",
                        "required": ["operation"],
                        "properties": {
                            "operation": { "type": "string", "enum": ["open_files", "drop_files", "focus_window", "focus", "invoke", "set_value", "toggle", "select", "expand", "collapse", "set_range_value", "scroll_into_view", "mouse_down", "mouse_up", "middle_click", "triple_click", "modifier_click", "key_down", "key_up", "hold_key"] },
                            "files": {"type":"array","minItems":1,"maxItems":32,"items":{"type":"string","minLength":1,"maxLength":4096},
                                "description":"Host-approved absolute paths. Require background_only and a target_window_id. open_files requires a separately authorized app that may activate itself. drop_files requires a registered receiver and window-relative x/y. Windows uses physical pixels, macOS uses points. Never replay."},
                            "x": {"type":"number","minimum":0,"description":"drop_files only. Distance right of window left edge."},
                            "y": {"type":"number","minimum":0,"description":"drop_files only. Distance below window top edge."},
                            "element_id": { "type": "string", "description": "Opaque generation-scoped element id for semantic actions." },
                            "value": { "description": "String for set_value; number for set_range_value." },
                            "target_window_id": { "type": "string", "description": "Opaque session-scoped window id for pixel/input actions." },
                            "at": { "type": "object", "description": "Backend-neutral screen coordinate with space, point, extent, and dpi metadata." },
                            "button": { "type": "string", "enum": ["left", "right", "middle"], "default": "left" },
                            "modifier": { "type": "string", "description": "Modifier name such as ctrl or shift." },
                            "key": { "type": "string" },
                            "duration_ms": { "type": "integer", "minimum": 1, "maximum": 5000 }
                        },
                        "additionalProperties": false
                    },
                    "strategy": { "type": "string", "enum": ["semantic_only", "pixel_only", "prefer_semantic", "prefer_pixel"], "default": "prefer_semantic" },
                    "fallback_policy": { "type": "string", "enum": ["allow", "deny", "require_explicit"], "default": "deny" },
                    "execution_mode": { "type": "string", "enum": ["background_preferred", "background_only", "takeover_only"], "default": "background_preferred", "description": "Use background_only to refuse driver activation and global input. On Windows use a supported UI Automation element or a registered file receiver." }
                },
                "additionalProperties": false
            }),
        ),
        tool_definition(
            "computer_use",
            "Execute a bounded computer-use action batch. macOS prefers application/Accessibility-scoped background execution and renders a virtual cursor in returned screenshots; unsupported pointer paths fall back to foreground takeover. Pointer coordinates are pixels in one current screenshot frame. Pointer batches and explicit screenshot actions return a fresh image by default; set include_screenshot=false for compact output.",
            json!({
                "type": "object",
                "required": ["actions"],
                "properties": {
                    "window_id": {
                        "type": "string",
                        "description": "Optional opaque session-scoped foreground window id."
                    },
                    "browser_target_id": {
                        "type": "string", "minLength":1, "maxLength":128,
                        "description": "With browser_tab_id and explicit window_id from browser_desktop, require the selected browser tab and owned native window before each input."
                    },
                    "browser_tab_id": {
                        "type": "string", "minLength":1, "maxLength":128,
                        "description": "Selected tab for guarded desktop input. No global shortcuts. Refresh browser refs after native actions."
                    },
                    "capture_id": {
                        "type": "string", "minLength": 1,
                        "description": "For one pointer action, use the latest PNG's pixels. Window captures enforce background_only and keep the result image window-scoped. Consumed once, expires after 60s."
                    },
                    "include_screenshot": {
                        "type": "boolean",
                        "description": "Return a fresh PNG after the batch. When omitted, pointer batches and explicit screenshot actions return an image; keyboard/text-only batches remain compact."
                    },
                    "include_action_details": {
                        "type": "boolean",
                        "default": false,
                        "description": "Include full broker execution details for each action instead of compact outcome summaries."
                    },
                    "execution_mode": {
                        "type": "string",
                        "enum": ["background_preferred", "background_only", "takeover_only"],
                        "default": "background_preferred",
                        "description": "background_only refuses global input and takeover. Windows strict pointer actions require capture_id from an inactive window screenshot. For text use set_value on an editable element. takeover_only requires the foreground."
                    },
                    "actions": actions
                },
                "additionalProperties": false
            }),
        ),
        tool_definition(
            "computer_screenshot",
            "Capture a display PNG or pass window_id for isolated window pixels even when covered. Use metadata.capture_id for one pointer action in that image.",
            json!({
                "type": "object",
                "properties": {
                    "screen_id": { "type": "string", "minLength": 1 },
                    "window_id": { "type": "string", "minLength": 1 }
                },
                "not": { "required": ["screen_id", "window_id"] },
                "additionalProperties": false
            }),
        ),
        tool_definition(
            "computer_validate",
            "Validate a window or element without rebinding it. When both IDs are supplied, check that the window owns the element.",
            json!({
                "type": "object",
                "properties": {
                    "window_id": { "type": "string" },
                    "element_id": { "type": "string" }
                },
                "minProperties": 1,
                "additionalProperties": false
            }),
        ),
    ];
    tools.extend(browser::definitions());
    tools
}

fn tool_definition(name: &str, description: &str, input_schema: Value) -> Value {
    json!({ "name": name, "description": description, "inputSchema": input_schema })
}

fn tool_success(structured: Value, text: &str) -> Value {
    tool_success_with_image(structured, text, None)
}

fn tool_success_with_image(
    structured: Value,
    text: impl Into<String>,
    output: Option<&EncodedFrame>,
) -> Value {
    // Move already-serialized trees into content instead of cloning their text.
    let mut item = json!({ "type": "text" });
    item["text"] = Value::String(text.into());
    let mut content = vec![item];
    if let Some(output) = output {
        content.push(output.image());
    }
    let mut result = json!({"isError":false});
    result["content"] = Value::Array(content);
    result["structuredContent"] = structured;
    result
}

fn tool_error(code: impl Into<String>, message: impl Into<String>) -> Value {
    let code = code.into();
    let message = message.into();
    json!({
        "content": [{ "type": "text", "text": format!("{code}: {message}") }],
        "structuredContent": { "error": { "code": code, "message": message } },
        "isError": true,
    })
}

fn tool_broker_error(error: &BrokerError) -> Value {
    let code = error.code().to_owned();
    let message = error.to_string();
    json!({
        "content": [{ "type": "text", "text": message }],
        "structuredContent": {
            "error": {
                "code": code,
                "message": message,
                "outcome_unknown": error.outcome_unknown(),
                "retryable": error.retryable(),
            }
        },
        "isError": true,
    })
}

fn execution_tool_result(
    result: alice_computer_use_core::ComputerExecutionResult,
    mode: ComputerExecutionMode,
) -> Value {
    let is_error = result.final_outcome != ComputerExecutionOutcome::Performed;
    let mut structured = match serde_json::to_value(&result) {
        Ok(structured) => structured,
        Err(error) => return tool_error("SERIALIZATION_ERROR", error.to_string()),
    };
    if mode == ComputerExecutionMode::BackgroundOnly
        && result.final_outcome == ComputerExecutionOutcome::Unsupported
    {
        structured["error"] = json!({"code":"BACKGROUND_UNAVAILABLE", "message":result.explanation, "retryable":false});
    } else if is_error
        && matches!(
            &result.requested_intent,
            ComputerExecutionIntent::Pixel {
                action: ComputerAction::DeliverFiles { .. },
                ..
            }
        )
    {
        let unknown = result.final_outcome == ComputerExecutionOutcome::OutcomeUnknown;
        structured["error"] = json!({
            "code": if unknown { "FILE_DELIVERY_UNKNOWN" } else { "FILE_DELIVERY_FAILED" },
            "message":result.explanation,"retryable":false,"outcome_unknown":unknown
        });
    }
    json!({
        "content": [{ "type": "text", "text": result.explanation }],
        "structuredContent": structured,
        "isError": is_error,
    })
}

fn json_rpc_error(code: i64, message: impl Into<String>) -> Value {
    json!({ "code": code, "message": message.into() })
}

fn sidecar_path() -> PathBuf {
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--sidecar" {
            if let Some(path) = args.next() {
                return PathBuf::from(path);
            }
        }
    }
    if cfg!(windows) {
        PathBuf::from("target/release/alice-computer.exe")
    } else {
        PathBuf::from("target/release/alice-computer")
    }
}

fn main() {
    #[cfg(windows)]
    if let Err(error) = WinNativeBackend::attach_to_input_desktop() {
        // Keep secure desktops fail-closed. A Codex sandbox desktop can be
        // attached to the user's Default desktop before the sidecar is
        // spawned; if Windows denies that transition, health remains
        // protected and the broker refuses side effects.
        eprintln!("{SERVER_NAME}: interactive desktop attach skipped: {error}");
    }
    let server = McpServer::new(sidecar_path());
    let result = stdio::serve(&server, io::stdin().lock(), io::stdout().lock());
    drop(server);
    if let Err(error) = result {
        eprintln!("{SERVER_NAME}: {error}");
        process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alice_computer_use_core::{
        CoordinateSpace, DisplayId, DpiScale, FrameId, FramePixelFormat, Point,
    };
    use std::time::SystemTime;

    #[test]
    fn file_delivery_refuses_ambiguous_inputs_before_opening_a_session() {
        let server = McpServer::new("missing-sidecar".into());
        let path = std::env::temp_dir().join("sample-private-file");
        let open = json!({"operation":"open_files", "target_window_id":"w", "files":[path]});
        let drop =
            json!({"operation":"drop_files", "target_window_id":"w", "files":[path],"x":1,"y":2});
        for intent in [open.clone(), drop.clone()] {
            let parsed = file_intent(
                intent.as_object().unwrap(),
                intent["operation"].as_str().unwrap(),
            )
            .unwrap();
            assert!(matches!(
                parsed,
                ComputerExecutionIntent::Pixel {
                    action: ComputerAction::DeliverFiles { .. },
                    ..
                }
            ));
        }
        for args in [
            json!({"intent":open}),
            json!({"intent":drop,"execution_mode":"takeover_only"}),
            json!({"intent":open,"execution_mode":"background_only","fallback_policy":"allow"}),
            json!({"intent":drop,"execution_mode":"background_only","strategy":"semantic_only"}),
            json!({"intent":{"operation":"drop_files","target_window_id":"w","files":[path]},"execution_mode":"background_only"}),
            json!({"intent":{"operation":"open_files","target_window_id":"w","files":[path],"x":3,"y":4},"execution_mode":"background_only"}),
            json!({"intent":{"operation":"open_files","target_window_id":"w","files":["sample-private-file"]},"execution_mode":"background_only"}),
            json!({"intent":{"operation":"drop_files","target_window_id":"w","files":[path],"x":-1,"y":1},"execution_mode":"background_only"}),
        ] {
            let result = server.execute(args);
            assert_eq!(
                result["structuredContent"]["error"]["code"],
                "INVALID_ARGUMENTS"
            );
            assert!(!result.to_string().contains("sample-private-file"));
        }
        assert!(server.session.lock().unwrap().is_none());
    }

    #[test]
    fn mcp_handshake_does_not_require_desktop_startup() {
        let server = McpServer::new(PathBuf::from(
            "/private/tmp/alice-computer-mcp-missing-sidecar-test",
        ));
        let initialize = server
            .handle(JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(json!(1)),
                method: "initialize".into(),
                params: None,
            })
            .expect("initialize has an id-bearing response");
        assert_eq!(initialize["result"]["serverInfo"]["name"], SERVER_NAME);

        let health = server
            .handle(JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(json!(2)),
                method: "tools/call".into(),
                params: Some(json!({
                    "name": "computer_health",
                    "arguments": {}
                })),
            })
            .expect("health has an id-bearing response");
        assert_eq!(health["result"]["isError"], true);
        assert_eq!(
            health["result"]["structuredContent"]["error"]["code"],
            "COMPUTER_UNAVAILABLE"
        );
        assert!(server
            .session
            .lock()
            .expect("MCP session is not poisoned")
            .is_none());
    }

    #[test]
    fn wait_only_batches_do_not_start_desktop_or_require_a_window() {
        let server = McpServer::new(PathBuf::from(
            "/private/tmp/alice-computer-mcp-missing-sidecar-test",
        ));
        let result = server
            .handle(JsonRpcRequest {
                jsonrpc: "2.0".into(),
                id: Some(json!(1)),
                method: "tools/call".into(),
                params: Some(json!({
                    "name": "computer_use",
                    "arguments": {
                        "include_screenshot": false,
                        "actions": [{ "type": "wait", "duration_ms": 0 }]
                    }
                })),
            })
            .expect("computer_use has an id-bearing response");
        assert_eq!(result["result"]["isError"], false);
        assert_eq!(
            result["result"]["structuredContent"]["actions"][0]["status"],
            "performed"
        );
        assert!(server
            .session
            .lock()
            .expect("MCP session is not poisoned")
            .is_none());
    }

    #[test]
    fn computer_use_tool_exposes_the_standard_action_vocabulary() {
        let tools = tool_definitions();
        assert_eq!(
            tools
                .iter()
                .filter(|t| t["name"].as_str().unwrap().starts_with("computer_"))
                .count(),
            6
        );
        assert!(!tools
            .iter()
            .any(|tool| tool["name"] == "computer_capabilities"));
        let computer_use = tools
            .iter()
            .find(|tool| tool["name"] == "computer_use")
            .expect("computer_use is discoverable");
        let action_types = &computer_use["inputSchema"]["properties"]["actions"]["items"]
            ["properties"]["type"]["enum"];
        for action in [
            "click",
            "double_click",
            "scroll",
            "type",
            "wait",
            "keypress",
            "drag",
            "move",
            "screenshot",
        ] {
            assert!(action_types
                .as_array()
                .expect("action type enum is an array")
                .iter()
                .any(|value| value == action));
        }
        let observe = tools
            .iter()
            .find(|tool| tool["name"] == "computer_observe")
            .expect("computer_observe remains available");
        assert_eq!(
            observe["inputSchema"]["properties"]["capabilities"]["type"],
            "boolean"
        );
        assert_eq!(
            observe["inputSchema"]["properties"]["include_screenshot"]["default"],
            false
        );
        assert_eq!(
            computer_use["inputSchema"]["properties"]["capture_id"]["type"],
            "string"
        );
        for tool in tools
            .iter()
            .filter(|t| t["name"] == "computer_use" || t["name"] == "computer_execute")
        {
            let modes = &tool["inputSchema"]["properties"]["execution_mode"];
            assert_eq!(modes["default"], "background_preferred");
            assert!(modes["enum"]
                .as_array()
                .unwrap()
                .contains(&json!("background_only")));
        }
    }

    pub(super) fn test_frame() -> CaptureFrameMetadata {
        CaptureFrameMetadata {
            frame_id: FrameId::new("frame-1"),
            display_id: DisplayId::new("display-1"),
            topology_generation: 1,
            coordinate_space: CoordinateSpace::ScreenshotPixel,
            desktop_origin: Point { x: 0.0, y: 0.0 },
            width: 800,
            height: 600,
            pixel_format: FramePixelFormat::Bgra8,
            stride: 3_200,
            dpi: DpiScale::ONE,
            scale: DpiScale::ONE,
            pixel_to_desktop_scale: Some(DpiScale::ONE),
            captured_at: Some(SystemTime::UNIX_EPOCH),
            content_revision: 1,
            stale_topology: false,
        }
    }

    #[test]
    fn invalid_pointer_and_keyboard_fields_cannot_be_defaulted_to_real_actions() {
        let frame = test_frame();
        for action in [
            json!({"type":"click","button":false,"x":10,"y":20}),
            json!({"type":"drag","path":[[0,0,4],[1,1]]}),
            json!({"type":"keypress","keys":["  "]}),
            json!({"type":"wait","duration_ms":10001}),
        ] {
            assert!(parse_computer_use_action(&action, Some(&frame), None).is_err());
        }
    }

    #[test]
    fn computer_use_coordinates_are_bound_to_the_captured_frame() {
        let frame = test_frame();
        let step = parse_computer_use_action(
            &json!({ "type": "click", "x": 12, "y": 34 }),
            Some(&frame),
            Some(WindowId::new("window-1")),
        )
        .expect("click parses");
        let ComputerUseStep::Actions(actions) = step else {
            panic!("click should become an action");
        };
        let ComputerAction::Click { at } = &actions[0] else {
            panic!("click should stay a left click");
        };
        assert_eq!(at.space, CoordinateSpace::ScreenshotPixel);
        assert_eq!(
            at.frame_id.as_ref().map(ToString::to_string),
            Some("frame-1".into())
        );
        assert_eq!(
            at.display_id.as_ref().map(ToString::to_string),
            Some("display-1".into())
        );
        assert_eq!(at.point, Point { x: 12.0, y: 34.0 });
    }

    #[test]
    fn computer_use_maps_signed_scroll_and_key_aliases() {
        let frame = test_frame();
        let step = parse_computer_use_action(
            &json!({
                "type": "scroll",
                "x": 20,
                "y": 30,
                "scroll_x": -4,
                "scroll_y": 8
            }),
            Some(&frame),
            None,
        )
        .expect("scroll parses");
        let ComputerUseStep::Actions(actions) = step else {
            panic!("scroll should become actions");
        };
        assert_eq!(actions.len(), 1);
        assert!(matches!(
            &actions[0],
            ComputerAction::ModifiedPointer {
                action: ComputerPointerAction::Scroll {
                    delta_x: -4,
                    delta_y: 8,
                    ..
                },
                modifiers,
            } if modifiers.is_empty()
        ));
        assert_eq!(normalize_key_name("CTRL"), "ctrl");
        assert_eq!(normalize_key_name("ARROWRIGHT"), "right");
    }

    #[test]
    fn computer_use_keypress_distinguishes_single_keys_from_hotkeys() {
        let single = parse_computer_use_action(
            &json!({ "type": "keypress", "keys": ["enter"] }),
            None,
            None,
        )
        .expect("single key parses");
        assert!(matches!(
            single,
            ComputerUseStep::Actions(actions)
                if matches!(actions.as_slice(), [ComputerAction::KeyPress { key, target: None }] if key == "enter")
        ));

        let hotkey = parse_computer_use_action(
            &json!({ "type": "keypress", "keys": ["ctrl", "l"] }),
            None,
            None,
        )
        .expect("hotkey parses");
        assert!(matches!(
            hotkey,
            ComputerUseStep::Actions(actions)
                if matches!(actions.as_slice(), [ComputerAction::Hotkey { keys, target: None }] if keys == &["ctrl", "l"])
        ));
    }

    #[test]
    fn parsed_single_keys_commit_or_dismiss_a_pending_overlay() {
        for (key, expected) in [
            ("Enter", true),
            ("Return", true),
            ("Escape", true),
            ("Esc", true),
            ("A", false),
        ] {
            let step =
                parse_computer_use_action(&json!({"type":"keypress","keys":[key]}), None, None)
                    .unwrap();
            let ComputerUseStep::Actions(actions) = step else {
                panic!("expected a keyboard action");
            };
            assert_eq!(action_commits_foreground_transition(&actions[0]), expected);
        }
    }

    #[test]
    fn global_transition_input_drops_stale_window_binding() {
        let action = ComputerAction::Hotkey {
            keys: vec!["meta".into(), "space".into()],
            target: Some(WindowId::new("old-window")),
        };
        let cleared = clear_window_target(action);
        assert!(matches!(
            cleared,
            ComputerAction::Hotkey { target: None, .. }
        ));
    }

    #[test]
    fn escape_dismissal_is_global_without_an_explicit_target() {
        let action = ComputerAction::Hotkey {
            keys: vec!["escape".into()],
            target: Some(WindowId::new("transient-menu")),
        };
        assert!(action_is_transient_dismissal(&action));
    }

    #[test]
    fn approval_profile_defaults_to_autonomous_for_stdio() {
        assert_eq!(approval_profile(None), ComputerApprovalProfile::Autonomous);
        for setting in ["1", "True", " yes "] {
            assert_eq!(
                approval_profile(Some(setting)),
                ComputerApprovalProfile::Conservative
            );
        }
    }

    #[test]
    fn computer_use_text_and_wait_do_not_require_a_screenshot_frame() {
        let text =
            parse_computer_use_action(&json!({ "type": "type", "text": "hello" }), None, None)
                .expect("text parses without a frame");
        assert!(matches!(text, ComputerUseStep::Actions(_)));
        assert!(!action_requires_frame(&json!({ "type": "wait" })));
        assert!(!action_requires_frame(&json!({ "type": "keypress" })));
        assert!(action_requires_frame(&json!({ "type": "click" })));
    }

    #[test]
    fn application_input_is_pid_scoped_but_desktop_shortcuts_stay_global() {
        let application = alice_computer_use_core::ApplicationIdentity {
            process_id: Some(42),
            executable_name: Some("Browser".into()),
            executable_path: None,
            executable_hash: None,
            process_architecture: alice_computer_use_core::ProcessArchitecture::Unknown,
            top_level_window_class: None,
            framework_hints: Vec::new(),
            version: None,
        };
        let typed = batch_execution_request(
            ComputerAction::TypeText {
                text: "hello".into(),
                target: Some(WindowId::new("old-window")),
                at: None,
            },
            Some(WindowId::new("old-window")),
            Some(application.clone()),
            false,
            ComputerExecutionMode::BackgroundPreferred,
        );
        if cfg!(target_os = "macos") {
            assert_eq!(typed.target_application(), Some(&application));
        } else {
            assert!(typed.target_application().is_none());
            assert!(matches!(
                &typed.intent,
                ComputerExecutionIntent::Pixel { target_window_id: Some(id), .. }
                    if id == &WindowId::new("old-window")
            ));
        }

        let shortcut = batch_execution_request(
            ComputerAction::Hotkey {
                keys: vec!["meta".into(), "tab".into()],
                target: Some(WindowId::new("old-window")),
            },
            Some(WindowId::new("old-window")),
            Some(application),
            false,
            ComputerExecutionMode::BackgroundPreferred,
        );
        assert!(shortcut.target_application().is_none());
        assert!(matches!(
            shortcut.intent,
            ComputerExecutionIntent::Pixel {
                target_window_id: Some(_),
                target_application: None,
                ..
            }
        ));
    }

    #[test]
    fn computer_use_preserves_multiple_modifiers_and_drag_waypoints() {
        let frame = test_frame();
        let step = parse_computer_use_action(
            &json!({
                "type": "drag",
                "button": "left",
                "keys": ["CTRL", "SHIFT"],
                "path": [
                    { "x": 1, "y": 2 },
                    { "x": 3, "y": 4 },
                    { "x": 5, "y": 6 }
                ]
            }),
            Some(&frame),
            None,
        )
        .expect("modified drag parses");
        let ComputerUseStep::Actions(actions) = step else {
            panic!("drag should become an action");
        };
        assert!(matches!(
            &actions[0],
            ComputerAction::ModifiedPointer {
                action: ComputerPointerAction::Drag { path, .. },
                modifiers,
            } if path.len() == 3
                && modifiers == &vec![String::from("ctrl"), String::from("shift")]
        ));

        let array_path = parse_computer_use_action(
            &json!({
                "type": "drag",
                "path": [[1, 2], [3, 4]]
            }),
            Some(&frame),
            None,
        )
        .expect("array drag path parses");
        let ComputerUseStep::Actions(actions) = array_path else {
            panic!("array drag should become an action");
        };
        assert!(matches!(
            &actions[0],
            ComputerAction::Drag { from, to, .. }
                if from.point == Point { x: 1.0, y: 2.0 }
                    && to.point == Point { x: 3.0, y: 4.0 }
        ));
    }

    #[test]
    fn computer_use_rejects_coordinates_outside_the_frame() {
        let error = parse_computer_use_action(
            &json!({ "type": "move", "x": 800, "y": 0 }),
            Some(&test_frame()),
            None,
        )
        .expect_err("edge coordinate must be rejected");
        assert_eq!(
            error["structuredContent"]["error"]["code"],
            "INVALID_COORDINATE"
        );
    }
}
