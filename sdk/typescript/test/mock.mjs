// No desktop access. Echo arguments to verify the actual JSON on the wire.
import { createInterface } from "node:readline";
import { strict as assert } from "node:assert";
import { isAbsolute } from "node:path";

const scenario = process.argv[2];
const browser = { target_id: "B", tab_id: "T", profile: "isolated_new", headless: true };
let listener;
let initialized = false;
let calls = 0;
for await (const line of createInterface({ input: process.stdin })) {
  const { jsonrpc, id, method, params } = JSON.parse(line);
  assert.equal(jsonrpc, "2.0");
  const respond = result => console.log(JSON.stringify({ jsonrpc, id, result }));
  if (method === "initialize") {
    assert.equal(params.protocolVersion, "2024-11-05");
    respond({ protocolVersion: scenario === "old" ? "old" : params.protocolVersion,
      capabilities: scenario === "legacy" ? {} : { experimental: { "alice/windowCapture": {} } } });
    continue;
  }
  if (method === "notifications/initialized") {
    assert.equal(id, undefined);
    initialized = true;
    continue;
  }
  assert.ok(initialized);
  if (method === "tools/list") {
    respond({ tools: [{ name: "computer_observe" }] });
    continue;
  }
  assert.equal(method, "tools/call");
  if (scenario === "hang") continue;
  if (scenario === "exit") process.exit(1);
  if (scenario === "mismatch") {
    console.log(JSON.stringify({ jsonrpc, id: id + 1, result: {} }));
    continue;
  }
  const { name, arguments: args } = params;
  const data = { name, args, calls: ++calls };
  if (name === "computer_use" && scenario !== "missing") data.actions = [{ index: 0, outcome: "performed" }];
  if (name === "computer_execute") data.final_outcome = "performed";
  if (name === "computer_execute" && ["open_files", "drop_files"].includes(args.intent.operation)) {
    const { intent } = args;
    const { operation, files } = intent;
    const drop = operation === "drop_files";
    assert.deepEqual(args, { execution_mode: "background_only", strategy: "pixel_only", fallback_policy: "deny", intent });
    assert.ok(files.length >= 1 && files.length <= 32 && files.every(isAbsolute));
    assert.deepEqual(intent, { operation, target_window_id: "desk", files, ...(drop ? { x: 0, y: 17.5 } : {}) });
    data.fallback_used = scenario === "desktop_fallback";
    const backend = scenario.startsWith("desktop_win") ? "win-native" : "mac-native";
    let detail = `backend=${backend}; route=background_${operation}`;
    if (scenario === "desktop_bad_route") detail = "backend=private; route=background_drop_files";
    if (scenario === "desktop_win_wrong_operation") detail = "backend=win-native; route=background_open_files";
    if (scenario === "desktop_win_suffix") detail += " private bytes";
    data.verification = { verified: scenario === "desktop_unverified" ? !drop : drop, detail };
    if (scenario === "desktop_file_error") {
      data.error = { code: "ACTION_FAILED", message: "private bytes " + files[0],
        retryable: true, outcome_unknown: true };
      data.final_outcome = "outcome_unknown";
    }
  }
  const content = [{ type: "text", text: "ok" }];
  if (name === "computer_screenshot" || args.include_screenshot) {
    if (name !== "get_browser_state") {
      data[name === "computer_screenshot" ? "metadata" : "screenshot"] = { capture_id: "frame-1" };
    }
    content.push({ type: "image", mimeType: "image/png", data: scenario === "bad" ? "!!!!" : "iVBORw0KGgo=" });
  }
  if (["browser_prepare", "browser_reconnect", "get_browser_state"].includes(name)) {
    if (name === "browser_prepare") {
      browser.profile = args.profile?.mode ?? "isolated_new";
      browser.headless = browser.profile === "existing" ? null : args.headless ?? true;
    } else if (args.target_id !== browser.target_id) {
      respond({ isError: true, content: [], structuredContent: { error: { code: "BROWSER_TARGET_STALE" } } });
      continue;
    }
    if (name === "browser_reconnect") {
      assert.deepEqual(Object.keys(args), ["target_id"]);
      if (scenario !== "same_target") browser.target_id += ":new";
      if (scenario !== "same_tab") browser.tab_id += ":new";
      if (scenario === "changed_profile") browser.profile = "existing";
      if (scenario === "changed_headless") browser.headless = !browser.headless;
    }
    data.target_id = browser.target_id;
    data.tabs = [{ tab_id: browser.tab_id, title: "", url: "about:blank" }];
    data.tabs_truncated = false;
    if (name !== "get_browser_state") {
      const mode = browser.profile;
      Object.assign(data, { profile: mode, headless: browser.headless, tab_id: browser.tab_id });
      if (args.profile || name === "browser_reconnect") data.lifecycle = {
        process_ends_with_session: mode !== "existing", profile_persists_after_session: mode !== "isolated_new",
      };
      if (scenario === "wrong_profile") data.profile = "isolated_new";
      if (scenario === "wrong_headless") delete data.headless;
      if (scenario === "wrong_lifecycle") data.lifecycle.process_ends_with_session = true;
    } else if (args.tab_id) {
      data.tab_id = args.tab_id;
      data.snapshot = {
        outline: "Search", truncated: false,
        continuation: null,
        content_refs: [{ ref: "scope:1", role: "iframe", name: "Results", frame_depth: 0,
          shadow_depth: 0, origin: "https://frame.example" }],
        coverage: { frames: 2, shadow_roots: 1, skipped_frames: 1 },
        refs: [{ ref: "p1:7", name: "Search", role: "textbox", actions: ["type"], frame_depth: 1, shadow_depth: 1 }],
      };
      if (scenario === "drop") data.snapshot.refs.push({
        ref: "p1:8", role: "generic", name: "Drop reports", actions: ["drop_files"], frame_depth: 0, shadow_depth: 0,
      });
      if (args.scope_ref || args.continuation) {
        Object.assign(data.snapshot, { frame_origin: "https://frame.example", content_refs: [] });
      }
      if (args.scope_ref) Object.assign(data.snapshot, { continuation: "opaque:2", truncated: true });
      if (args.wait_ms !== undefined) {
        const timed_out = args.query === "Missing";
        data.wait = { timed_out, attempts: args.wait_ms ? 2 : 1 };
        if (timed_out) Object.assign(data.snapshot, { outline: "", refs: [] });
      }
    }
  } else if (name === "browser_desktop") {
    assert.deepEqual(Object.keys(args).sort(), ["action", "tab_id", "target_id"]);
    const active = args.action === "activate";
    Object.assign(data, {
      target_id: args.target_id, tab_id: scenario === "wrong_tab" ? "other" : args.tab_id,
      active, tab_visible: active, window_id: "W",
      window: { id: scenario === "wrong_window" ? "other" : "W", active,
        title: "", bounds: {}, process_id: 123, screen_id: null },
    });
  } else if (name === "browser_events") {
    assert.ok(!("execution_mode" in args));
    Object.assign(data, { target_id: args.target_id, active: args.action !== "stop" });
    if (args.action === "start") {
      listener = { tab_id: args.tab_id ?? null, network: args.network ?? false, next_after: 0 };
      Object.assign(data, listener);
      if (scenario === "wrong_network") data.network = !listener.network;
    } else if (!listener) {
      data.error = { code: "BROWSER_EVENTS_INACTIVE" };
    } else if (args.action === "stop") {
      listener = undefined;
    } else {
      const tab_id = listener.tab_id ?? "T";
      const events = [{ seq: 1, kind: "tab_changed", tab_id, origin: "https://example.org" }];
      if (listener.network) events.push({
        seq: 2, kind: "request", tab_id, origin: "https://example.org", request_id: "r1",
        method: "GET", resource_type: "Document", headers: "sensitive", body: "sensitive",
      }, {
        seq: 3, kind: "response", tab_id, request_id: "r1", status: 200,
        from_disk_cache: scenario === "bad_cache" ? 0 : false,
      }, {
        seq: 4, kind: "finished", tab_id, request_id: "r1",
        duration_ms: scenario === "bad_duration" ? -1 : 18, encoded_bytes: scenario === "bad_size" ? 2 ** 53 : 0,
      });
      const after = args.after ?? 0;
      const available = events.filter(e => e.seq > after);
      const page = available.slice(0, args.limit ?? 64);
      Object.assign(data, listener, {
        events: page, next_after: page.at(-1)?.seq ?? after, dropped: 0, has_more: available.length > page.length,
        timed_out: !page.length && !!args.wait_ms, tabs_truncated: false, network_partial: false,
      });
      if (scenario === "bad_cursor") data.next_after++;
      if (scenario === "wrong_tab") page[0].tab_id = "other";
      if (scenario === "bad_origin") page[0].origin += "/sensitive";
    }
  } else if (["browser_set_input_files", "browser_drop_files", "browser_download"].includes(name)) {
    if (scenario === "drop") {
      assert.equal(name, "browser_drop_files");
      assert.equal(args.ref, "p1:8");
    }
    Object.assign(data, {
      target_id: scenario === "wrong_target" ? "other" : args.target_id,
      tab_id: scenario === "wrong_tab" ? "other" : args.tab_id,
      effect: "dispatched", contents: "private bytes",
    });
    if (name === "browser_download") {
      assert.deepEqual(Object.keys(args).sort(), ["destination_root", "ref", "tab_id", "target_id"]);
      assert.ok(isAbsolute(args.destination_root));
      data.download_id = scenario === "wrong_id_path" ? "../bad" : "doc_1.txt";
      data.bytes = scenario === "wrong_bytes" ? -1 : 0;
    } else {
      assert.deepEqual(Object.keys(args).sort(), ["files", "ref", "tab_id", "target_id"]);
      assert.ok(args.files.length >= 1 && args.files.length <= 32 && args.files.every(isAbsolute));
      data.file_count = scenario === "wrong_count" ? 0 : args.files.length;
    }
    if (scenario === "file_error") {
      data.error = { code: "BROWSER_FILE_FAILED", message: JSON.stringify(args), outcome_unknown: true, retryable: true };
    }
    if (scenario === "file_unknown") data.outcome_unknown = true;
  } else if (name === "browser_dialog") {
    delete data.args;
    data.target_id = args.target_id;
    data.tab_id = scenario === "wrong_tab" ? "other" : args.tab_id;
    assert.ok(!("execution_mode" in args));
    if (args.action === "inspect") {
      assert.deepEqual(Object.keys(args).sort(), ["action", "tab_id", "target_id"]);
      if (scenario !== "missing") {
        data.dialog = scenario === "none" ? null : { dialog_id: "D", kind: "prompt", message: "Name?" };
      }
    } else if (args.dialog_id !== "D") {
      data.error = { code: "BROWSER_DIALOG_STALE", outcome_unknown: false };
    } else if (scenario === "dialog_unknown") {
      data.error = { code: "BROWSER_DIALOG_OPEN", message: "private answer", outcome_unknown: true, retryable: true };
    } else if (scenario !== "missing") {
      if (args.action === "accept") assert.ok(["", "😀".repeat(1024)].includes(args.prompt_text));
      else assert.ok(!("prompt_text" in args));
      data.effect = "dispatched";
    }
  } else if (name === "browser_close") {
    data.closed = true;
  } else if (name.startsWith("browser_")) {
    if (scenario === "key_failed" && ["browser_type", "browser_press_key"].includes(name)) {
      data.error = { code: "BROWSER_DISCONNECTED", outcome_unknown: true };
    } else if (scenario === "error") data.error = { code: "BROWSER_REF_STALE", message: "private details" };
    else if (scenario !== "missing") {
      Object.assign(data, { target_id: args.target_id, tab_id: args.tab_id ?? "T2", effect: "dispatched" });
      if (args.wait_ms !== undefined) {
        const stable = args.wait_ms > 0;
        data.wait = { attempts: stable ? 2 : 0, elapsed_ms: stable ? 10 : 0, stable, timed_out: false };
      }
      if (scenario === "wrong_tab") data.tab_id = "other";
    }
  }
  if (name === "computer_observe" && args.query) {
    data.query = { matched_count: 1, scanned_count: 4, timed_out: false, attempts: 2 };
  }
  if (scenario === "error" && name === "computer_use") {
    data.error = { code: "STALE_CAPTURE", action_index: 1, message: "private", retryable: true };
    data.actions = [{ index: 0, type: "type", outcome: "performed" }];
  } else if (scenario === "error" && name === "computer_execute") {
    data.final_outcome = "outcome_unknown";
    data.explanation = "private";
  } else if (scenario === "error" && name === "computer_validate") {
    console.log(JSON.stringify({ jsonrpc, id, error: { code: -32602, message: "invalid" } }));
    continue;
  }
  respond({ structuredContent: data, isError: !!data.error || data.final_outcome === "outcome_unknown", content });
}
