//! Exercise the production MCP process, broker, client and framed JSON using
//! this test executable as the sidecar. Never access pixels or inject input.
use alice_computer_use_sidecar_protocol::{
    decode_json, error_response, ok_response, read_frame, write_frame, RpcError, RpcRequest,
    BACKEND_NAME, CAPABILITY_CONTRACT_VERSION, PROTOCOL_VERSION,
};
use serde_json::{json, Value};
use std::{
    env,
    io::{self, BufRead, BufReader, Write},
    process::{self, Command, Stdio},
};

const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

fn window(x: i32) -> Value {
    json!({"id":"w", "process_id":42, "title":"fixture", "active":true, "bounds":{
        "space":"desktop_physical","point":{"x":x,"y":0},"extent":{"width":1,"height":1},
        "dpi":{"x":1,"y":1}
    }})
}

fn semantics(generation: u64, limit: u64) -> Value {
    let count = limit.min(128);
    let mut elements = Vec::new();
    for i in 0..count {
        let name = match i {
            0 => "Editor".to_owned(),
            1 => "Save".to_owned(),
            2 if generation >= 9 => "Ready".to_owned(),
            _ => format!("Item {i}"),
        };
        let role = if i == 0 { "Window" } else { "Button" };
        elements.push(json!({
            "id":format!("e-{generation}-{i}"),
            "parent_id":(i != 0).then(|| format!("e-{generation}-0")),
            "child_ids":[], "role":role, "control_type":role, "name":name,
            "enabled":true, "focused":false, "focusable":false, "offscreen":false,
            "bounds":window(-1)["bounds"], "selected":false,
            "capabilities":{"invokable":i != 0,"editable":false,"selectable":false,
                "scrollable":false,"expandable":false,"toggleable":false,
                "range_adjustable":false,"scroll_into_view":false}
        }));
    }
    elements[0]["child_ids"] =
        Value::Array(elements.iter().skip(1).map(|e| e["id"].clone()).collect());
    json!({"session_id":"s","window_id":"w","root_element_id":elements[0]["id"],"elements":elements,
        "metadata":{"generation":generation,"max_depth":6,"max_elements":limit,"truncated":count < 128,
        "uia_init_micros":0,"tree_walk_micros":0,"property_read_micros":0,"total_micros":0,"element_count":count}})
}

fn profile() -> Value {
    let ok = json!({"status":"supported","provenance":{"source":"static"}});
    json!({
        "window_id":"w", "application":{"process_id":42,"process_architecture":"unknown","framework_hints":[]},
        "framework_hint":"unknown",
        "observation":{"window":ok,"pixel":ok,"semantic":ok,"frame":ok},
        "input":{"pointer":ok,"keyboard":ok,"text":ok},
        "semantic_actions":{"focus":ok,"invoke":ok,"set_value":ok,"toggle":ok,"select":ok,
                            "expand_collapse":ok,"range_value":ok,"scroll_into_view":ok},
        "execution":{"semantic_preferred":ok,"pixel_fallback_available":ok},
        "environment":{"access_boundary":"allowed","display_compatibility":ok,"topology_compatibility":ok},
        "restrictions":{"elevation_required":false,"foreground_required":false,"reasons":[]},
        "cache_hit":false,"known_gaps":[],
        "timings":{"window_probe_ms":0,"uia_probe_ms":0,"security_probe_ms":0,"total_ms":0}
    })
}

fn sidecar() {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut count = 0;
    let mut generation = 6;
    let mut frame = Value::Null;
    let mut encoded = false;
    while let Some(bytes) = read_frame(&mut input).unwrap() {
        let req: RpcRequest = decode_json(&bytes).unwrap();
        let params = req.params;
        let result = match req.method.as_str() {
            "hello" => json!({"protocol_version": PROTOCOL_VERSION, "backend": BACKEND_NAME,
                "capability_contract_version":CAPABILITY_CONTRACT_VERSION, "sidecar_version":"fixture",
                "capabilities":[], "pid":process::id()}),
            "health" => {
                json!({"ready":true,"initialized":true,"session_count":0,"pid":process::id()})
            }
            "session.create" => json!({"session_id":"s"}),
            "session.close" => json!({"closed":true}),
            "session.cleanup_pressed" => json!({"cleaned":true}),
            "shutdown" => json!({"closed_sessions":0,"stopped":true}),
            "display.topology" => {
                let size = json!({"width":1,"height":1});
                let rect = json!({"origin":{"x":-1,"y":0},"size":size});
                json!({
                    "primary_display_id":"primary", "topology_generation":1,
                    "virtual_desktop_bounds":rect,
                    "displays":[{"id":"primary","primary":true,"physical_bounds":rect,
                        "work_area":rect,"physical_size":size,"logical_size":size,
                        "dpi":{"x":1,"y":1},"scale":{"x":1,"y":1}}]
                })
            }
            "frame.capture_window" if params["window_id"] == "denied" => {
                let error = RpcError::new("ACCESS_DENIED", "no recording access");
                write_frame(&mut output, &error_response(req.request_id, error)).unwrap();
                continue;
            }
            "frame.capture_window" if params["window_id"] == "mismatched" => {
                // Do not accept another window's valid frame, even with identical bounds.
                json!({"metadata":frame,"window_id":"w"})
            }
            "observe" | "frame.capture" | "frame.capture_window" => {
                count += 1;
                encoded = false;
                let display = if req.method == "observe" {
                    "primary"
                } else if req.method == "frame.capture_window" {
                    assert_eq!(params, json!({"session_id":"s", "window_id":"w"}));
                    "secondary"
                } else {
                    // A bound action must never issue an implicit recapture.
                    params["display_id"].as_str().unwrap()
                };
                frame = json!({"frame_id":format!("frame-{count}"),"display_id":display,
                    "topology_generation":1,"coordinate_space":"screenshot_pixel",
                    "desktop_origin":{"x":-1,"y":0},"width":1,"height":1,"stride":4,
                    "pixel_format":"bgra8","dpi":{"x":1,"y":1},"scale":{"x":1,"y":1},
                    "pixel_to_desktop_scale":{"x":1,"y":1},"content_revision":count});
                if req.method == "observe" {
                    json!({"session_id":"s","windows":[window(-1)],"active_window":"w","screens":[],"frame":frame})
                } else if req.method == "frame.capture_window" {
                    frame["frame_id"] = json!(format!("window-{count}"));
                    json!({"metadata":frame,"window_id":"w"})
                } else {
                    json!({"metadata":frame})
                }
            }
            "semantic.observe" => {
                generation += 1;
                semantics(generation, params["max_elements"].as_u64().unwrap())
            }
            "semantic.validate" => json!({"valid":true}),
            "semantic.element_window" => {
                if params["element_id"] == "other-id" {
                    json!("other")
                } else {
                    json!("w")
                }
            }
            "frame.encode" => {
                assert_eq!(params["base64"], true);
                assert_eq!(params["frame_id"], frame["frame_id"]);
                assert!(!encoded);
                encoded = true;
                let mut metadata = frame.clone();
                metadata["mime_type"] = json!("image/png");
                json!({"screenshot":{"metadata":metadata,"bytes":PNG},"encoding":"png",
                    "cache_hit":false,"encode_micros":2,"transport_bytes":0})
            }
            "window.list" => {
                let x = if encoded && frame["display_id"] == "moved" {
                    5
                } else {
                    -1
                };
                let mut windows = vec![window(x)];
                for id in ["denied", "mismatched"] {
                    let mut extra = window(-1);
                    extra["active"] = json!(false);
                    extra["id"] = json!(id);
                    windows.push(extra);
                }
                json!(windows)
            }
            "capability.probe" => profile(),
            "execution.perform" => {
                // Synthetic success is only valid for this one exact binding.
                assert_eq!(
                    env::var("ALICE_COMPUTER_MCP_REQUIRE_APPROVAL").unwrap(),
                    "0"
                );
                let request = &params["execution_request"];
                let pixel = &request["intent"]["Pixel"];
                let at = &pixel["action"]["Click"]["at"];
                assert_eq!(pixel["target_window_id"], "w");
                assert_eq!(at["display_id"], "secondary");
                assert_eq!(at["frame_id"], frame["frame_id"]);
                assert_eq!(at["point"], json!({"x":0.0,"y":0.0}));
                if cfg!(target_os = "macos")
                    || frame["frame_id"].as_str().unwrap().starts_with("window-")
                {
                    assert_eq!(request["execution_mode"], "background_only");
                }
                json!({
                    "requested_intent":request["intent"],"selected_strategy":"pixel_only",
                    "final_outcome":"performed","verification":{"verified":false},
                    "fallback_used":false,"attempts":[],"explanation":"simulated input",
                    "timing":{"policy_ms":0,"semantic_attempt_ms":0,"fallback_decision_ms":0,
                              "pixel_attempt_ms":0,"verification_ms":0,"total_ms":0}
                })
            }
            "frame.metadata" => {
                assert_eq!(params["frame_id"], frame["frame_id"]);
                if frame["display_id"] == "evicted" {
                    json!({"state":"evicted"})
                } else {
                    json!({"state":"current","metadata":frame})
                }
            }
            other => panic!("unexpected RPC {other}"),
        };
        write_frame(&mut output, &ok_response(req.request_id, &result)).unwrap();
        output.flush().unwrap();
        if req.method == "shutdown" {
            break;
        }
    }
}

fn main() {
    if env::args().nth(1).as_deref() == Some("serve") {
        return sidecar();
    }
    check_adapter(true);
    check_adapter(false);
    println!("capture_stdio passed");
}

fn check_adapter(approval: bool) {
    let mut mcp = Command::new(env!("CARGO_BIN_EXE_alice-computer-mcp"))
        .env(
            "ALICE_COMPUTER_MCP_REQUIRE_APPROVAL",
            if approval { "1" } else { "0" },
        )
        .arg("--sidecar")
        .arg(env::current_exe().unwrap())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(mcp.stdout.take().unwrap());
    let mut call = |name: &str, arguments: Value| {
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}});
        writeln!(mcp.stdin.as_mut().unwrap(), "{request}").unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()["result"].take()
    };
    let health = call("computer_health", json!({}));
    // An older peer omitting the capability must not advertise window support.
    assert_eq!(
        health["structuredContent"]["background_only_supported"],
        false
    );
    assert_eq!(
        health["structuredContent"]["window_capture_supported"],
        false
    );
    assert_eq!(
        health["structuredContent"]["approval_profile"],
        if approval {
            "conservative"
        } else {
            "autonomous"
        }
    );
    let layout = call("computer_observe", json!({"display_metadata":true}));
    let data = &layout["structuredContent"];
    assert_eq!(data["display"][0]["id"], "primary", "{layout}");
    assert_eq!(data["display_topology"]["topology_generation"], 1);
    assert_eq!(data["capabilities"]["screenshot"], false);
    assert!(data["screenshot"].is_null());
    assert_eq!(layout["content"].as_array().unwrap().len(), 1);
    let meta = call("computer_observe", json!({"screenshot_metadata":true}));
    assert_eq!(
        meta["structuredContent"]["screenshot"]["frame_id"],
        "frame-1"
    );
    assert_eq!(
        meta["structuredContent"]["screenshot"]["format"], "bgra8",
        "{meta}"
    );
    assert_eq!(meta["content"].as_array().unwrap().len(), 1);
    let observed = call(
        "computer_observe",
        json!({"window_id":"w","semantic":true,"include_screenshot":true}),
    );
    assert_eq!(observed["structuredContent"]["generation"], 7, "{observed}");
    assert_eq!(observed["content"][1]["data"], PNG);
    let screenshot = &observed["structuredContent"]["screenshot"];
    assert_eq!(screenshot["frame_id"], "frame-2");
    assert_eq!(screenshot["capture_window_id"], "w");
    assert_eq!(screenshot["capture_scope"], "display");
    let id = screenshot["capture_id"].as_str().unwrap();
    assert!(observed["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains(id));
    let pointer = |id: &str| json!({"capture_id":id,"actions":[{"type":"click","x":1,"y":0}]});
    // An out-of-range coordinate fails after frame validation and before input.
    let invalid = call("computer_use", pointer(id));
    assert_eq!(
        invalid["structuredContent"]["error"]["code"], "INVALID_ACTION",
        "{invalid}"
    );
    let replay = call("computer_use", pointer(id));
    assert_eq!(
        replay["structuredContent"]["error"]["code"],
        "STALE_CAPTURE"
    );
    for scenario in ["moved", "evicted"] {
        let image = call("computer_screenshot", json!({"screen_id":scenario}));
        let id = image["structuredContent"]["metadata"]["capture_id"]
            .as_str()
            .unwrap();
        let stale = call("computer_use", pointer(id));
        assert_eq!(
            stale["structuredContent"]["error"]["code"], "STALE_CAPTURE",
            "{stale}"
        );
    }
    let image = call("computer_screenshot", json!({"screen_id":"secondary"}));
    let metadata = &image["structuredContent"]["metadata"];
    let mode = if cfg!(target_os = "macos") {
        "background_only"
    } else {
        "background_preferred"
    };
    let result = call(
        "computer_use",
        json!({
            "capture_id":metadata["capture_id"], "execution_mode":mode,
            "actions":[{"type":"click","x":0,"y":0}]
        }),
    );
    let data = &result["structuredContent"];
    if !health["structuredContent"]["input_monitor_available"]
        .as_bool()
        .unwrap()
    {
        assert_eq!(data["error"]["code"], "USER_ACTIVITY_UNKNOWN", "{data}");
        println!("No native input monitor. Verified fail-closed admission.");
    } else if approval {
        assert_eq!(data["error"]["code"], "APPROVAL_REQUIRED", "{data}");
        println!("Conservative profile denied unapproved input.");
    } else {
        assert_eq!(result["isError"], false, "{result}");
        assert_eq!(data["coordinate_frame_id"], metadata["frame_id"]);
        assert_eq!(data["actions"][0]["outcome"], "performed");
        assert_eq!(data["actions"][0]["verified"], false);
        assert_eq!(data["screenshot"]["display_id"], "secondary");
        assert_ne!(data["screenshot"]["capture_id"], metadata["capture_id"]);
        println!("Confirmed secondary-display dispatch and fresh follow-up image.");
    }
    let args = json!({"window_id":"w", "semantic":true, "compact":true,
        "query":{"role":"button", "text":"eAD", "actionable_only":true},
        "include_screenshot":true, "wait_ms":1000});
    let filtered = call("computer_observe", args);
    let data = &filtered["structuredContent"];
    assert_eq!(
        data["query"],
        json!({"matched_count":1,"scanned_count":128,"attempts":2,"timed_out":false})
    );
    assert_eq!(data["generation"], 9);
    let element = &data["semantic"]["elements"][0];
    assert_eq!(element["id"], "e-9-2");
    assert_eq!(element["name"], "Ready");
    assert_eq!(element["selected"], false);
    assert_eq!(element["capabilities"], json!({"invokable":true}));
    assert!(element.get("child_ids").is_none());
    assert!(element.get("range_value").is_none());
    assert_eq!(element["parent_id"], "e-9-0");
    assert_eq!(element["bounds"]["point"]["x"], -1.0);
    assert_eq!(filtered["content"][1]["data"], PNG);
    assert_eq!(
        serde_json::from_str::<Value>(filtered["content"][0]["text"].as_str().unwrap()).unwrap(),
        *data
    );
    // The approval path checks topology only. No earlier probe or poll
    // may capture a display, even when native monitoring is available.
    let expected_frame = if result["isError"] == false {
        "frame-7"
    } else {
        "frame-6"
    };
    assert_eq!(data["screenshot"]["frame_id"], expected_frame);
    for (id, valid) in [("e-9-2", true), ("other-id", false)] {
        let check = call(
            "computer_validate",
            json!({"window_id":"w","element_id":id}),
        );
        assert_eq!(check["isError"], !valid);
        if !valid {
            assert_eq!(
                check["structuredContent"]["error"]["code"],
                "WINDOW_MISMATCH"
            );
        }
    }
    // An element outside the window list must not inherit foreground policy
    // or fall through to the synthetic execution endpoint.
    let rejected = call(
        "computer_execute",
        json!({
            "intent":{"operation":"invoke","element_id":"other-id"},
            "strategy":"semantic_only"
        }),
    );
    let expected = if health["structuredContent"]["input_monitor_available"] == true {
        "INVALID_REQUEST"
    } else {
        "USER_ACTIVITY_UNKNOWN"
    };
    assert_eq!(
        rejected["structuredContent"]["error"]["code"], expected,
        "{rejected}"
    );
    let missing = call(
        "computer_observe",
        json!({"window_id":"w","semantic":true,
        "query":{"text":"Ready"},"max_elements":2,"wait_ms":5}),
    );
    let data = &missing["structuredContent"];
    assert_eq!(data["query"]["timed_out"], true);
    assert_eq!(data["query"]["attempts"], 1);
    assert_eq!(data["query"]["scanned_count"], 2);
    assert_eq!(data["truncated"], true);
    assert_eq!(data["semantic"]["elements"], json!([]));
    assert_eq!(data["semantic"]["metadata"]["element_count"], 0);
    assert_eq!(missing["content"].as_array().unwrap().len(), 1);

    let full = call("computer_observe", json!({"window_id":"w","semantic":true}));
    let compact = call(
        "computer_observe",
        json!({"window_id":"w","semantic":true,"compact":true}),
    );
    let targeted = call(
        "computer_observe",
        json!({"window_id":"w","semantic":true,"compact":true,"query":{"text":"Save"}}),
    );
    assert!(full["structuredContent"].get("query").is_none());
    assert_eq!(
        full["structuredContent"]["semantic"]["elements"]
            .as_array()
            .unwrap()
            .len(),
        128
    );
    assert_eq!(
        compact["structuredContent"]["semantic"]["elements"]
            .as_array()
            .unwrap()
            .len(),
        128
    );
    assert_eq!(targeted["structuredContent"]["query"]["matched_count"], 1);
    let sizes = [full, compact, targeted].map(|value| serde_json::to_vec(&value).unwrap().len());
    println!(
        "128-element MCP result bytes: full={} compact={} compact_single={}",
        sizes[0], sizes[1], sizes[2]
    );
    assert!(sizes[1] < sizes[0] * 3 / 4 && sizes[2] < sizes[0] / 10);
    for (id, code) in [
        ("gone", "INVALID_WINDOW"),
        ("denied", "ACCESS_DENIED"),
        ("mismatched", "INVALID_RESPONSE"),
    ] {
        let failure = call("computer_screenshot", json!({"window_id":id}));
        assert_eq!(
            failure["structuredContent"]["error"]["code"], code,
            "{failure}"
        );
        assert_eq!(failure["content"].as_array().unwrap().len(), 1);
        assert_eq!(failure["content"][0]["type"], "text");
    }
    let info = call(
        "computer_observe",
        json!({
            "window_id":"w", "screenshot_scope":"window", "screenshot_metadata":true
        }),
    );
    let meta = &info["structuredContent"]["screenshot"];
    assert_eq!(meta["capture_scope"], "window");
    assert_eq!(meta["capture_window_id"], "w");
    assert!(meta["capture_id"].is_null());
    assert_eq!(info["content"].as_array().unwrap().len(), 1);
    let scoped = call(
        "computer_observe",
        json!({
            "window_id":"w", "screenshot_scope":"window", "include_screenshot":true,
            "semantic":true, "query":{"text":"Save"}, "wait_ms":300
        }),
    );
    let shot = &scoped["structuredContent"]["screenshot"];
    assert_eq!(shot["capture_scope"], "window");
    assert!(shot["frame_id"].as_str().unwrap().starts_with("window-"));
    assert_eq!(scoped["content"][1]["data"], PNG);
    let mismatch = call(
        "computer_use",
        json!({
            "capture_id":shot["capture_id"], "window_id":"other",
            "actions":[{"type":"click","x":0,"y":0}]
        }),
    );
    assert_eq!(
        mismatch["structuredContent"]["error"]["code"],
        "STALE_CAPTURE"
    );
    let image = call("computer_screenshot", json!({"window_id":"w"}));
    let mut args = json!({
        "capture_id":image["structuredContent"]["metadata"]["capture_id"],
        "actions":[{"type":"click","x":0,"y":0}]
    });
    let mut takeover = args.clone();
    takeover["execution_mode"] = json!("takeover_only");
    let denied = call("computer_use", takeover);
    assert_eq!(
        denied["structuredContent"]["error"]["code"],
        "INVALID_ARGUMENTS"
    );
    let replay = call("computer_use", args.clone());
    assert_eq!(
        replay["structuredContent"]["error"]["code"],
        "STALE_CAPTURE"
    );
    if cfg!(any(windows, target_os = "macos")) {
        let image = call("computer_screenshot", json!({"window_id":"w"}));
        let source = &image["structuredContent"]["metadata"];
        args["capture_id"] = source["capture_id"].clone();
        // No explicit mode. The fixture checks that this can only issue background input.
        let action = call("computer_use", args);
        let data = &action["structuredContent"];
        if result["isError"] == false {
            assert_eq!(action["isError"], false, "{action}");
            assert_eq!(data["coordinate_frame_id"], source["frame_id"]);
            assert_eq!(data["screenshot"]["capture_scope"], "window");
            assert_eq!(data["screenshot"]["capture_window_id"], "w");
            assert!(data["result_frame_id"]
                .as_str()
                .unwrap()
                .starts_with("window-"));
            assert_ne!(data["screenshot"]["capture_id"], source["capture_id"]);
        } else {
            assert_eq!(
                data["error"]["code"],
                result["structuredContent"]["error"]["code"]
            );
        }
    }
    mcp.stdin.take();
    assert!(mcp.wait().unwrap().success());
}
