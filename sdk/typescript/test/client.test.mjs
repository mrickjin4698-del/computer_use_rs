import assert from "node:assert/strict";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { Computer, ToolError, TransportError } from "@alice-computer/sdk";

const mock = fileURLToPath(new URL("./mock.mjs", import.meta.url));
async function connect(t, scenario = "ok", timeoutMs = 5000) {
  const client = await Computer.connect({
    mcpPath: process.execPath, mcpArgs: [mock, scenario], executionMode: "background_only", timeoutMs,
  });
  t.after(() => client.close());
  return client;
}

test("one session, typed tool options, PNG bytes and capture binding", async t => {
  const client = await connect(t);
  assert.equal((await client.tools())[0].name, "computer_observe");
  const options = {
    semantic: true, window_id: "w", compact: true, include_screenshot: true,
    query: { role: "button", text: "Save", actionable_only: true }, wait_ms: 250,
  };
  const [health, view, shot] = await Promise.all([
    client.health(), client.observe(options), client.screenshot({ screen_id: "d" }),
  ]);
  assert.deepEqual([health.data.calls, view.data.calls, shot.data.calls], [1, 2, 3]);
  assert.equal(health.data.name, "computer_health");
  assert.deepEqual(view.data.args, options);
  assert.equal(view.data.query.matched_count, 1);
  assert.equal(shot.data.args.screen_id, "d");
  for (const result of [view, shot]) {
    assert.equal(result.capture_id, "frame-1");
    assert.deepEqual([...result.png], [137, 80, 78, 71, 13, 10, 26, 10]);
  }
  await assert.rejects(client.click(1, 2, {}), /capture_id/);
  const click = await client.click(1, 2, { capture_id: shot.capture_id });
  assert.equal(click.data.calls, 4);
  assert.deepEqual(click.data.args, {
    actions: [{ type: "click", x: 1, y: 2, button: "left" }],
    capture_id: "frame-1", execution_mode: "background_only",
  });
  const intent = { operation: "invoke", element_id: "e" };
  const result = await client.execute(intent, { execution_mode: "takeover_only" });
  assert.deepEqual(result.data.args, { intent, execution_mode: "takeover_only" });
  assert.equal((await client.validate({ element_id: "e" })).data.name, "computer_validate");
  await client.close();
  await assert.rejects(client.health(), TransportError);
});

for (const [scenario, backend] of [["ok", "mac-native"], ["desktop_win", "win-native"]]) {
  test(`desktop file actions force background delivery and expose the confirmed ${backend} route`, async t => {
    const client = await Computer.connect({
      mcpPath: process.execPath, mcpArgs: [mock, scenario], executionMode: "takeover_only",
    });
    t.after(() => client.close());
    const files = [mock];
    const opened = await client.openFiles({ window_id: "desk", files });
    const dropped = await client.dropFiles({ window_id: "desk", files: Array(32).fill(mock), x: 0, y: 17.5 });
    for (const [result, operation, verified] of [[opened, "open_files", false], [dropped, "drop_files", true]]) {
      assert.deepEqual(result, { data: { final_outcome: "performed", fallback_used: false,
        verification: { detail: `backend=${backend}; route=background_${operation}`, verified } } });
    }
    assert.equal((await client.health()).data.calls, 3);
  });
}

test("desktop files reject missing targets, bad paths, counts and points before dispatch", async t => {
  const client = await connect(t);
  for (const files of [[], Array(33).fill(mock), "private", ["private"], [mock + "\0"], Array(1)]) {
    await assert.rejects(client.openFiles({ window_id: "desk", files }), e => !String(e).includes("private"));
  }
  await assert.rejects(client.openFiles({ window_id: " ", files: [mock] }), TypeError);
  for (const y of [true, -1, NaN, Infinity, "private", undefined]) {
    await assert.rejects(client.dropFiles({ window_id: "desk", files: [mock], x: 0, y }), RangeError);
  }
  assert.equal((await client.health()).data.calls, 1);
});

test("desktop files redact replies, reject unexpected delivery and never replay", async t => {
  const client = await connect(t, "desktop_file_error");
  const args = { window_id: "desk", files: [mock] };
  for (const send of [() => client.openFiles(args), () => client.dropFiles({ ...args, x: 0, y: 17.5 })]) {
    await assert.rejects(send(), e => {
      assert.ok(e instanceof ToolError && e.outcome_unknown && !e.retryable);
      const text = String(e) + JSON.stringify(e.data);
      assert.ok(!text.includes("private") && !text.includes(mock));
      return true;
    });
  }
  assert.equal((await client.health()).data.calls, 3);
  for (const scenario of ["desktop_bad_route", "desktop_unverified", "desktop_fallback",
    "desktop_win_wrong_operation", "desktop_win_suffix"]) {
    const other = await connect(t, scenario);
    await assert.rejects(other.dropFiles({ ...args, x: 0, y: 17.5 }),
      e => e instanceof TransportError && e.outcome_unknown && !String(e).includes("private"));
  }
});

test("refuse ambiguous and unconfirmed window images", async t => {
  const client = await connect(t);
  await assert.rejects(client.screenshot({ window_id: " " }), TypeError);
  await assert.rejects(client.screenshot({ window_id: undefined }), TypeError);
  await assert.rejects(client.screenshot({ window_id: "w", screen_id: "d" }), TypeError);
  await assert.rejects(client.observe({ screenshot_scope: "window", include_screenshot: true }), TypeError);
  await assert.rejects(client.observe({ screenshot_scope: "window", window_id: "w" }), TypeError);
  await assert.rejects(client.screenshot({ window_id: "w" }), TransportError);
});

test("legacy peers never receive a window capture request", async t => {
  const client = await connect(t, "legacy");
  await assert.rejects(client.screenshot({ window_id: "w" }), { code: "UNSUPPORTED" });
  await assert.rejects(client.observe({ window_id: "w", screenshot_scope: "window", include_screenshot: true }),
    { code: "UNSUPPORTED" });
  assert.equal((await client.health()).data.calls, 1);
});

test("isolated browser passes exact arguments and returns tab PNG without desktop capture ID", async t => {
  const client = await connect(t);
  const { data: ready } = await client.browserPrepare({ allow_launch: true });
  assert.deepEqual(ready.args, { allow_launch: true });
  const target = { target_id: ready.target_id };
  const page = { ...target, tab_id: ready.tab_id };
  const tabs = await client.getBrowserState(target);
  assert.equal(tabs.data.snapshot, undefined);
  assert.deepEqual(tabs.data.args, target);
  const options = { ...page, query: "Search", max_elements: 8, include_screenshot: true };
  const view = await client.getBrowserState(options);
  assert.deepEqual(view.data.args, options);
  assert.equal(view.capture_id, undefined);
  assert.deepEqual([...view.png], [137, 80, 78, 71, 13, 10, 26, 10]);
  assert.equal(view.data.snapshot.coverage.skipped_frames, 1);
  assert.equal(view.data.snapshot.refs[0].shadow_depth, 1);
  const ref = view.data.snapshot.refs[0].ref;
  for (const [method, name, args] of [
    ["browserType", "browser_type", { ...page, ref, text: "测试", replace: true }],
    ["browserClick", "browser_click", { ...page, ref: "p2:3" }],
    ["browserPointer", "browser_pointer", { ...page, ref: "p3:4", kind: "scroll", delta_x: -5, delta_y: 30 }],
    ["browserPointer", "browser_pointer", { ...page, ref: "p4:4", kind: "hover" }],
    ["browserPointer", "browser_pointer", { ...page, ref: "p5:2", kind: "drag", destination_ref: "p5:3" }],
    ["browserNavigate", "browser_navigate", { ...page, url: "https://example.org/" }],
    ["browserTab", "browser_tab", { ...target, action: "new" }],
    ["browserTab", "browser_tab", { ...target, action: "close", tab_id: "T2" }],
    ["browserClose", "browser_close", target],
  ]) {
    const reply = await client[method](args);
    assert.equal(reply.data.name, name);
    assert.deepEqual(reply.data.args, args);
  }
});

test("browser input passes the requested stability budget once and rejects invalid budgets locally", async t => {
  const client = await connect(t);
  const input = { target_id: "B", tab_id: "T", ref: "R" };
  for (const [method, args] of [
    ["browserClick", {}], ["browserType", { text: "OK" }], ["browserPressKey", { key: "Tab" }],
    ["browserPointer", { kind: "drag", destination_ref: "D" }],
  ]) {
    for (const wait_ms of [0, 10000]) {
      const options = { ...input, ...args, wait_ms };
      const { data } = await client[method](options);
      assert.deepEqual(data.args, options);
      assert.equal(data.wait.stable, !!wait_ms);
    }
    for (const wait_ms of [-1, true, 0.3, 10001]) {
      await assert.rejects(client[method]({ ...input, ...args, wait_ms }), /wait_ms/);
    }
  }
  assert.equal((await client.health()).data.calls, 9);
});

test("browser events support all tabs, one tab, repeatable cursors and metadata-only observations", async t => {
  const client = await connect(t);
  const target_id = "B";
  assert.equal((await client.browserEvents({ target_id, action: "start" })).data.tab_id, null);
  assert.equal((await client.browserEvents({ target_id, action: "read" })).data.network, false);
  assert.equal((await client.browserEvents({ target_id, action: "stop" })).data.active, false);
  await assert.rejects(client.browserEvents({ target_id, action: "read" }),
    e => e instanceof ToolError && e.code === "BROWSER_EVENTS_INACTIVE");
  const options = { target_id, action: "start", tab_id: "T2", network: true };
  const pending = client.browserEvents(options);
  options.network = false;
  const { data: start } = await pending;
  const { data: first } = await client.browserEvents({ target_id, action: "read", after: start.next_after, limit: 1 });
  assert.equal(first.has_more, true);
  assert.equal(first.events[0].kind, "tab_changed");
  const more = { target_id, action: "read", after: first.next_after, wait_ms: 0 };
  const { data: second } = await client.browserEvents(more);
  assert.deepEqual((await client.browserEvents(more)).data, second);
  assert.equal(second.has_more || second.network_partial, false);
  assert.deepEqual(second.events, [
    { seq: 2, kind: "request", tab_id: "T2", origin: "https://example.org", request_id: "r1",
      method: "GET", resource_type: "Document" },
    { seq: 3, kind: "response", tab_id: "T2", request_id: "r1", status: 200, from_disk_cache: false },
    { seq: 4, kind: "finished", tab_id: "T2", request_id: "r1", duration_ms: 18, encoded_bytes: 0 },
  ]);
  const { data: empty } = await client.browserEvents({ ...more, after: second.next_after, wait_ms: 10000 });
  assert.deepEqual([empty.next_after, empty.timed_out, empty.events], [4, true, []]);
});

test("browser event phases and limits are validated before dispatch", async t => {
  const client = await connect(t);
  for (const [action, options] of [
    ["unknown", {}], ["start", { tab_id: "" }], ["start", { network: 1 }], ["start", { after: 0 }],
    ["start", { limit: 1 }], ["read", { network: false }], ["read", { tab_id: "T" }],
    ["read", { after: 2 ** 53 }], ["read", { after: -1 }], ["read", { limit: 0 }], ["read", { limit: 257 }],
    ["read", { wait_ms: false }], ["read", { wait_ms: 10001 }], ["stop", { network: false }], ["stop", { wait_ms: 0 }],
  ]) await assert.rejects(client.browserEvents({ target_id: "B", action, ...options }));
  assert.equal((await client.health()).data.calls, 1);
});

test("browser events verify listener scope, metadata and cursor", async t => {
  for (const scenario of ["bad_cursor", "wrong_tab", "bad_origin", "wrong_network", "bad_cache", "bad_duration", "bad_size"]) {
    const client = await connect(t, scenario);
    await assert.rejects(async () => {
      await client.browserEvents({ target_id: "B", action: "start", tab_id: "T", network: true });
      await client.browserEvents({ target_id: "B", action: "read" });
    }, error => error instanceof TransportError && error.outcome_unknown === (scenario === "wrong_network"));
  }
});

test("visible browser binds desktop input to the requested window and tab", async t => {
  const client = await connect(t);
  const { data: ready } = await client.browserPrepare({ allow_launch: true, headless: false });
  const { target_id, tab_id } = ready;
  assert.equal(ready.headless, false);
  assert.equal((await client.browserDesktop({ target_id, tab_id, action: "inspect" })).data.active, false);
  const { data: desktop } = await client.browserDesktop({ target_id, tab_id, action: "activate" });
  assert.ok(desktop.active && desktop.tab_visible);
  const pin = { window_id: desktop.window_id, browser_target_id: target_id, browser_tab_id: tab_id };
  const batch = await client.act([{ type: "keypress", keys: ["Tab"] }], pin);
  const click = await client.click(1, 2, { ...pin, capture_id: "C" });
  for (const [key, value] of Object.entries(pin)) {
    assert.equal(batch.data.args[key], value);
    assert.equal(click.data.args[key], value);
  }
  assert.equal((await client.browserReconnect({ target_id })).data.headless, false);
});

test("browser desktop requires a complete binding with a native input action", async t => {
  const client = await connect(t);
  await assert.rejects(client.browserPrepare({ allow_launch: false, profile: { mode: "existing" }, headless: true }));
  await assert.rejects(client.browserPrepare({ allow_launch: true, headless: 0 }));
  await assert.rejects(client.browserDesktop({ target_id: "B", tab_id: "T", action: "open" }));
  const pin = { window_id: "W", browser_target_id: "B", browser_tab_id: "T" };
  for (const key of Object.keys(pin)) {
    await assert.rejects(client.act([{ type: "type", text: "X" }], { ...pin, [key]: undefined }), /browser_tab_id/);
  }
  await assert.rejects(client.act([{ type: "wait" }, { type: "screenshot" }], pin), /desktop input/);
  assert.equal((await client.health()).data.calls, 1);
});

test("browser desktop refuses a mismatched window or tab and classifies activation as a mutation", async t => {
  for (const [action, scenario] of [["inspect", "wrong_window"], ["activate", "wrong_tab"]]) {
    const client = await connect(t, scenario);
    await assert.rejects(client.browserDesktop({ target_id: "B", tab_id: "T", action }),
      error => error instanceof TransportError && error.outcome_unknown === (action === "activate"));
  }
});

test("drag rejects invalid endpoints or deltas before dispatch", async t => {
  const client = await connect(t);
  for (const args of [
    { kind: "drag", ref: "A" },
    { kind: "drag", ref: "", destination_ref: "B" },
    { kind: "drag", ref: "A", destination_ref: " " },
    { kind: "drag", ref: "A", destination_ref: "A" },
    { kind: "drag", ref: "A", destination_ref: "B", delta_x: -20 },
    { kind: "scroll", ref: "A", destination_ref: "B", delta_y: 30 },
  ]) {
    await assert.rejects(client.browserPointer({ target_id: "B", tab_id: "T", ...args }), TypeError);
  }
  assert.equal((await client.health()).data.calls, 1);
});

const dialogPage = { target_id: "B", tab_id: "T" };
test("browser dialog inspection, explicit answers and dismissal", async t => {
  const client = await connect(t);
  const state = await client.browserDialog({ ...dialogPage, action: "inspect" });
  assert.deepEqual(state.data.dialog, { kind: "prompt", message: "Name?", dialog_id: "D" });
  const dialog_id = state.data.dialog.dialog_id;
  for (const prompt_text of ["", "😀".repeat(1024)]) {
    const result = await client.browserDialog({ ...dialogPage, action: "accept", dialog_id, prompt_text });
    assert.deepEqual(result.data, { ...dialogPage, effect: "dispatched" });
  }
  const dismissed = await client.browserDialog({ ...dialogPage, action: "dismiss", dialog_id });
  assert.deepEqual(dismissed.data, { ...dialogPage, effect: "dispatched" });
});

test("browser dialog rejects mismatched IDs, invalid options and oversized UTF-8", async t => {
  const client = await connect(t, "none");
  assert.equal((await client.browserDialog({ ...dialogPage, action: "inspect" })).data.dialog, null);
  for (const args of [
    { action: "inspect", dialog_id: "D" },
    { action: "accept" },
    { action: "dismiss", dialog_id: "D", prompt_text: "" },
    { action: "accept", dialog_id: "D", prompt_text: "\ud800" },
  ]) {
    await assert.rejects(client.browserDialog({ ...dialogPage, ...args }), TypeError);
  }
  await assert.rejects(client.browserDialog({
    ...dialogPage, action: "accept", dialog_id: "D", prompt_text: "😀".repeat(1024) + "x",
  }), RangeError);
  await assert.rejects(client.browserDialog({ ...dialogPage, action: "dismiss", dialog_id: "old" }),
    { code: "BROWSER_DIALOG_STALE", outcome_unknown: false });
  assert.equal((await client.health()).data.calls, 3);
});

test("unknown dialog outcomes never replay or echo an answer", async t => {
  const client = await connect(t, "dialog_unknown");
  await assert.rejects(client.browserDialog({
    ...dialogPage, action: "accept", dialog_id: "D", prompt_text: "private answer",
  }), error => {
    assert.ok(error instanceof ToolError);
    assert.equal(error.code, "BROWSER_DIALOG_OPEN");
    assert.equal(error.outcome_unknown, true);
    assert.equal(error.retryable, false);
    assert.doesNotMatch(error.stack + JSON.stringify(error.data), /private answer/);
    return true;
  });
  assert.equal((await client.health()).data.calls, 2);
});

test("missing dialog state is a read failure and wrong-tab dispatch remains unknown", async t => {
  const badRead = await connect(t, "missing");
  await assert.rejects(badRead.browserDialog({ ...dialogPage, action: "inspect" }),
    { name: "TransportError", outcome_unknown: false });
  const badWrite = await connect(t, "wrong_tab");
  await assert.rejects(badWrite.browserDialog({ ...dialogPage, action: "dismiss", dialog_id: "D" }),
    { name: "TransportError", outcome_unknown: true });
});

test("browser sends one wait request and returns final query status and PNG", async t => {
  const client = await connect(t);
  const page = { target_id: "B", tab_id: "T" };
  for (const [wait_ms, query] of [[0, "Search"], [50, "Missing"], [10000, "Search"]]) {
    const args = { ...page, query, wait_ms, include_screenshot: true };
    const result = await client.getBrowserState(args);
    assert.deepEqual(result.data.args, args);
    assert.deepEqual(result.data.wait, { timed_out: query === "Missing", attempts: wait_ms ? 2 : 1 });
    assert.deepEqual([...result.png], [137, 80, 78, 71, 13, 10, 26, 10]);
  }
  for (const wait_ms of [-1, 10001, 0.5, true]) {
    await assert.rejects(client.getBrowserState({ ...page, query: "Search", wait_ms }), RangeError);
  }
  await assert.rejects(client.getBrowserState({ ...page, wait_ms: 0 }), TypeError);
  await assert.rejects(client.getBrowserState({ target_id: "B", query: "X", wait_ms: 500 }), TypeError);
  assert.equal((await client.health()).data.calls, 4);
});

test("browser key dispatch and typing modes validate keys and ASCII boundaries before sending", async t => {
  const client = await connect(t);
  const element = { target_id: "B", tab_id: "T", ref: "box" };
  for (const [mode, text] of [["insert_text", "输入"], ["keystrokes", " ~Az9!" + "x".repeat(250)]]) {
    const args = { ...element, text, mode, replace: true };
    assert.deepEqual((await client.browserType(args)).data.args, args);
  }
  const keys = ["Enter", "Tab", "Shift+Tab", "Escape", "Backspace", "Delete", "ArrowUp",
    "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End", "Space"];
  for (const key of keys) {
    const args = { ...element, key };
    const { data } = await client.browserPressKey(args);
    assert.equal(data.name, "browser_press_key");
    assert.deepEqual(data.args, args);
  }
  for (const text of ["", "a\n", "\x1f", "\x7f", "é", "x".repeat(257)]) {
    await assert.rejects(client.browserType({ ...element, mode: "keystrokes", text }), RangeError);
  }
  await assert.rejects(client.browserType({ ...element, mode: "auto", text: "abc" }), TypeError);
  for (const invalid of [{ key: "Ctrl+L" }, { key: "enter" }, { key: "Tab", ref: " " }]) {
    await assert.rejects(client.browserPressKey({ ...element, ...invalid }), TypeError);
  }
  assert.equal((await client.health()).data.calls, keys.length + 3);
});

test("keyboard failures never trigger fallback or automatic reconnect", async t => {
  const client = await connect(t, "key_failed");
  const element = { target_id: "B", tab_id: "T", ref: "box" };
  const disconnected = error => error instanceof ToolError && error.code === "BROWSER_DISCONNECTED" && error.outcome_unknown;
  await assert.rejects(client.browserType({ ...element, mode: "keystrokes", text: "Ab" }), disconnected);
  await assert.rejects(client.browserPressKey({ ...element, key: "Enter" }), disconnected);
  assert.equal((await client.health()).data.calls, 3);
  const wrong = await connect(t, "wrong_tab");
  await assert.rejects(wrong.browserPressKey({ ...element, key: "Enter" }),
    error => error instanceof TransportError && error.outcome_unknown);
});

test("scoped browser snapshots preserve exact frame origins and page with an opaque continuation", async t => {
  const client = await connect(t);
  const page = { target_id: "B", tab_id: "T" };
  const frame = (await client.getBrowserState(page)).data.snapshot.content_refs[0];
  assert.equal(frame.role, "iframe");
  assert.equal(frame.origin, "https://frame.example");
  const args = { ...page, scope_ref: frame.ref, query: "Search", max_elements: 1 };
  const { data } = await client.getBrowserState(args);
  assert.deepEqual(data.args, args);
  assert.equal(data.snapshot.frame_origin, frame.origin);
  const options = { ...page, continuation: data.snapshot.continuation, include_screenshot: true };
  const next = await client.getBrowserState(options);
  assert.deepEqual(next.data.args, options);
  assert.equal(next.data.snapshot.continuation, null);
  assert.ok(next.png);
});

test("incompatible scope and continuation options are rejected locally", async t => {
  const client = await connect(t);
  for (const args of [
    { scope_ref: "S" }, { continuation: "C" }, { tab_id: "T", scope_ref: " " }, { tab_id: "T", continuation: "" },
    { tab_id: "T", scope_ref: "S", query: "q", wait_ms: 0 },
    ...[{ query: "q" }, { max_elements: 1 }, { wait_ms: 0 }, { scope_ref: "S" }].map(option =>
      ({ tab_id: "T", continuation: "C", ...option })),
  ]) await assert.rejects(client.getBrowserState({ target_id: "B", ...args }), TypeError);
  assert.equal((await client.health()).data.calls, 1);
});

test("explicit browser reconnect rotates target and tabs in each profile", async t => {
  for (const profile of [{ mode: "isolated_new" }, { mode: "isolated_named", name: "sample" }, { mode: "existing" }]) {
    const client = await connect(t);
    const { data: first } = await client.browserPrepare({ allow_launch: profile.mode !== "existing", profile });
    const { data: fresh } = await client.browserReconnect({ target_id: first.target_id });
    assert.deepEqual(fresh.args, { target_id: first.target_id });
    assert.equal(fresh.profile, profile.mode);
    assert.notEqual(fresh.target_id, first.target_id);
    assert.notEqual(fresh.tab_id, first.tab_id);
    await assert.rejects(client.getBrowserState({ target_id: first.target_id }),
      error => error instanceof ToolError && error.code === "BROWSER_TARGET_STALE");
    assert.deepEqual((await client.getBrowserState({ target_id: fresh.target_id })).data.tabs, fresh.tabs);
  }
});

test("reconnect requires a new target and the original browser profile", async t => {
  for (const scenario of ["same_target", "same_tab", "changed_profile", "changed_headless"]) {
    const client = await connect(t, scenario);
    await assert.rejects(client.browserReconnect({ target_id: " " }), TypeError);
    const { data } = await client.browserPrepare({ allow_launch: true });
    await assert.rejects(client.browserReconnect({ target_id: data.target_id }),
      error => error instanceof TransportError && error.outcome_unknown);
  }
});

test("browser profiles require matching consent and return the requested lifecycle", async t => {
  const client = await connect(t);
  for (const profile of [
    { mode: "isolated_new" }, { mode: "isolated_named", name: "A-b_".repeat(12) }, { mode: "existing" },
  ]) {
    const options = { allow_launch: profile.mode !== "existing", profile };
    const { data } = await client.browserPrepare(options);
    assert.deepEqual(data.args, options);
    assert.equal(data.profile, profile.mode);
    assert.equal(data.headless, profile.mode === "existing" ? null : true);
    assert.deepEqual(data.lifecycle, {
      process_ends_with_session: options.allow_launch, profile_persists_after_session: profile.mode !== "isolated_new",
    });
    assert.equal((await client.browserClose({ target_id: data.target_id })).data.closed, true);
  }
});

test("browser rejects invalid profiles and caller endpoints before dispatch", async t => {
  const client = await connect(t);
  for (const options of [
    { allow_launch: true, profile: { mode: "existing" } },
    { allow_launch: false, profile: { mode: "isolated_new" } },
    { allow_launch: false, profile: { mode: "isolated_named", name: "docs" } },
    { allow_launch: false, profile: { mode: "existing", endpoint: "invalid" } },
    { allow_launch: false, profile: { mode: "existing" }, endpoint: "invalid" },
    { allow_launch: true, profile: { mode: "other" } },
    { allow_launch: 1, profile: { mode: "isolated_new" } },
    ...[undefined, "", "-name", "_test", "文档", "../test", "test\n", "x".repeat(49)].map(name =>
      ({ allow_launch: true, profile: { mode: "isolated_named", name } })),
  ]) await assert.rejects(client.browserPrepare(options), TypeError);
  assert.equal((await client.health()).data.calls, 1);
});

test("unconfirmed browser profile, headless mode or lifecycle leaves outcome unknown", async t => {
  for (const scenario of ["wrong_profile", "wrong_headless", "wrong_lifecycle"]) {
    const client = await connect(t, scenario);
    await assert.rejects(client.browserPrepare({ allow_launch: false, profile: { mode: "existing" } }),
      error => error instanceof TransportError && error.outcome_unknown);
  }
});

const fileElement = { target_id: "B", tab_id: "T", ref: "file" };
const destination_root = fileURLToPath(new URL(".", import.meta.url));

test("file dispatch exposes only metadata and snapshots caller arguments", async t => {
  const client = await connect(t);
  const args = { ...fileElement, files: [mock, fileURLToPath(import.meta.url)] };
  const pending = client.browserSetInputFiles(args);
  args.files.length = 0;
  args.tab_id = "other";
  const confirmed = { target_id: "B", tab_id: "T", effect: "dispatched" };
  assert.deepEqual(await pending, { data: { ...confirmed, file_count: 2 } });
  assert.deepEqual(await client.browserDownload({ ...fileElement, destination_root }), {
    data: { ...confirmed, download_id: "doc_1.txt", bytes: 0 },
  });
});

test("dropping files uses its own action and snapshots caller arguments", async t => {
  const client = await connect(t, "drop");
  const page = { target_id: "B", tab_id: "T" };
  const snapshot = (await client.getBrowserState(page)).data.snapshot;
  const zone = snapshot.refs.find(r => r.actions.includes("drop_files"));
  const files = Array.from({ length: 32 }, (_, i) => destination_root + "sample-" + i + ".txt");
  const options = { ...page, ref: zone.ref, files };
  const pending = client.browserDropFiles(options);
  files.length = 0;
  options.tab_id = "other";
  assert.deepEqual(await pending, { data: { ...page, effect: "dispatched", file_count: 32 } });
  assert.equal((await client.health()).data.calls, 3);
});

test("invalid file paths and counts fail before dispatch", async t => {
  const client = await connect(t);
  for (const files of [[], Array(33).fill(mock), ["private"], [mock + "\0private"], mock, Array(1)]) {
    for (const action of ["browserSetInputFiles", "browserDropFiles"]) {
      await assert.rejects(client[action]({ ...fileElement, files }),
        error => !String(error).includes("private") && (error instanceof RangeError || error instanceof TypeError));
    }
  }
  await assert.rejects(client.browserDownload({ ...fileElement, destination_root: "relative" }), TypeError);
  assert.equal((await client.health()).data.calls, 1);
});

test("wrong browser file binding, count or download metadata leaves outcome unknown", async t => {
  for (const scenario of ["wrong_target", "wrong_tab", "wrong_count", "wrong_id_path", "wrong_bytes", "file_unknown"]) {
    const client = await connect(t, scenario);
    const result = ["wrong_count", "wrong_target"].includes(scenario)
      ? client.browserSetInputFiles({ ...fileElement, files: [mock] })
      : client.browserDownload({ ...fileElement, destination_root });
    await assert.rejects(result, error => error instanceof TransportError && error.outcome_unknown);
  }
});

test("dropping files with an unconfirmed page or count leaves outcome unknown", async t => {
  for (const scenario of ["wrong_target", "wrong_tab", "wrong_count", "file_unknown"]) {
    const client = await connect(t, scenario);
    await assert.rejects(client.browserDropFiles({ ...fileElement, files: [mock] }),
      e => e instanceof TransportError && e.outcome_unknown && !String(e).includes(mock));
  }
});

test("browser file errors never replay or echo sensitive payloads", async t => {
  const client = await connect(t, "file_error");
  for (const action of [
    () => client.browserSetInputFiles({ ...fileElement, files: [mock] }),
    () => client.browserDropFiles({ ...fileElement, files: [mock] }),
    () => client.browserDownload({ ...fileElement, destination_root }),
  ]) {
    await assert.rejects(action(), error => {
      assert.ok(error instanceof ToolError && error.outcome_unknown && !error.retryable);
      assert.equal(error.code, "BROWSER_FILE_FAILED");
      const message = String(error) + JSON.stringify(error.data);
      assert.ok(!message.includes("private bytes") && !message.includes(destination_root));
      return true;
    });
  }
  assert.equal((await client.health()).data.calls, 4);
});

test("browser validates launch consent, tab selection and snapshot limits before dispatch", async t => {
  const client = await connect(t);
  await assert.rejects(client.browserPrepare({ allow_launch: false }), TypeError);
  await assert.rejects(client.getBrowserState({ target_id: "B", query: "X" }), TypeError);
  await assert.rejects(client.getBrowserState({ target_id: "B", tab_id: "T", max_elements: 257 }), RangeError);
  await assert.rejects(client.browserTab({ target_id: "B", action: "close" }), TypeError);
  await assert.rejects(client.browserTab({ target_id: "B", action: "new", tab_id: "T" }), TypeError);
  assert.equal((await client.health()).data.calls, 1);
});

test("browser ref failures are not replayed", async t => {
  const client = await connect(t, "error");
  await assert.rejects(client.browserClick({ target_id: "B", tab_id: "T", ref: "p1:2" }),
    { name: "ToolError", code: "BROWSER_REF_STALE", outcome_unknown: false });
  assert.equal((await client.health()).data.calls, 2);
});

test("unconfirmed browser action closes the session and leaves queued reads unsent", async t => {
  const client = await connect(t, "missing");
  const page = { target_id: "B", tab_id: "T" };
  const action = client.browserType({ ...page, ref: "p1:2", text: "private" });
  const read = client.getBrowserState(page);
  await Promise.all([
    assert.rejects(action, { name: "TransportError", outcome_unknown: true }),
    assert.rejects(read, { name: "TransportError", outcome_unknown: false }),
  ]);
});

test("errors retain progress and outcome without replay or sensitive logs", async t => {
  const client = await connect(t, "error");
  await assert.rejects(client.act([{ type: "wait" }]), error => {
    assert.ok(error instanceof ToolError);
    assert.equal(error.action_index, 1);
    assert.equal(error.code, "STALE_CAPTURE");
    assert.equal(error.actions[0].outcome, "performed");
    assert.equal(error.retryable, false);
    assert.doesNotMatch(error.stack + JSON.stringify(error), /private/);
    return true;
  });
  await assert.rejects(client.execute({ operation: "toggle", element_id: "e" }),
    { code: "outcome_unknown", outcome_unknown: true });
  await assert.rejects(client.validate({ window_id: "w" }), { code: "-32602" });
  assert.equal((await client.health()).data.calls, 4);
});

for (const scenario of ["hang", "exit", "mismatch", "bad", "missing"]) {
  test(scenario + ": abandon lost action and never send queued work", async t => {
    const client = await connect(t, scenario, scenario === "hang" ? 1500 : 5000);
    const first = client.act([{ type: "wait" }], { include_screenshot: true });
    const queued = client.act([{ type: "wait" }]);
    await Promise.all([
      assert.rejects(first, { name: "TransportError", outcome_unknown: true }),
      assert.rejects(queued, { name: "TransportError", outcome_unknown: false }),
    ]);
  });
}

test("closing during an action cancels pending reads and can be repeated", async t => {
  const client = await connect(t, "hang");
  const action = assert.rejects(client.act([{ type: "wait" }]), { outcome_unknown: true });
  const read = assert.rejects(client.health(), { outcome_unknown: false });
  await new Promise(resolve => setImmediate(resolve));
  await Promise.all([client.close(), client.close(), action, read]);
});

test("connect cleans up on protocol and process errors", async t => {
  await assert.rejects(connect(t, "old"), /Unsupported MCP protocol/);
  await assert.rejects(Computer.connect({ mcpPath: mock + ".missing" }), TransportError);
  await assert.rejects(Computer.connect({ timeoutMs: 0 }), RangeError);
});

const mcpPath = process.env.ALICE_MCP_PATH;
test("real adapter lists tools and runs a wait without desktop input", { skip: !mcpPath }, async t => {
  const client = await Computer.connect({ mcpPath, sidecarPath: process.env.ALICE_SIDECAR_PATH });
  t.after(() => client.close());
  const tools = new Map((await client.tools()).map(tool => [tool.name, tool.inputSchema.properties]));
  assert.ok(tools.get("browser_prepare").headless);
  assert.ok(tools.get("computer_use").browser_target_id && tools.get("computer_use").browser_tab_id);
  for (const name of ["browser_click", "browser_type", "browser_press_key", "browser_pointer"]) {
    assert.ok(tools.get(name).wait_ms);
  }
  const stale = e => e instanceof ToolError && ["BROWSER_TARGET_STALE", "APPROVAL_REQUIRED"].includes(e.code);
  await assert.rejects(client.browserEvents({ target_id: "absent", action: "read", after: 0, limit: 1, wait_ms: 0 }), stale);
  await assert.rejects(client.browserDesktop({ target_id: "absent", tab_id: "absent", action: "inspect" }), stale);
  const result = await client.act([{ type: "wait", duration_ms: 0 }], { include_screenshot: false });
  assert.equal(result.data.actions[0].status, "performed");
  assert.equal(result.png, undefined);
});

const fixture = process.env.ALICE_FIXTURE_PATH;
test("Rust fixture returns compact semantics, PNG and a one-use capture", { skip: !mcpPath || !fixture }, async t => {
  const client = await Computer.connect({ mcpPath, sidecarPath: fixture });
  t.after(() => client.close());
  const layout = await client.observe({ display_metadata: true });
  assert.equal(layout.data.display_topology.primary_display_id, "primary");
  assert.equal(layout.data.screenshot, null);
  assert.equal(layout.png, undefined);
  const isolated = await client.screenshot({ window_id: "w" });
  assert.equal(isolated.data.metadata.capture_scope, "window");
  assert.equal(isolated.data.metadata.capture_window_id, "w");
  assert.ok(isolated.png && isolated.capture_id);
  const scope = { window_id: "w", screenshot_scope: "window" };
  const meta = await client.observe({ ...scope, screenshot_metadata: true });
  assert.equal(meta.data.screenshot.capture_scope, "window");
  assert.equal(meta.png, undefined);
  assert.equal(meta.capture_id, undefined);
  const scoped = await client.observe({ ...scope, include_screenshot: true });
  assert.ok(scoped.png && scoped.capture_id !== isolated.capture_id);
  const { data, png, capture_id } = await client.observe({
    window_id: "w", semantic: true, compact: true, include_screenshot: true,
    query: { text: "Save", actionable_only: true }, wait_ms: 500,
  });
  assert.equal(data.query.matched_count, 1);
  assert.deepEqual(data.semantic.elements.map(item => item.name), ["Save"]);
  const element = data.semantic.elements[0];
  assert.equal(element.child_ids, undefined);
  assert.ok((await client.validate({ window_id: "w", element_id: element.id })).data.valid);
  assert.equal(data.screenshot.width, 1);
  assert.equal(data.screenshot.height, 1);
  assert.deepEqual([...png.slice(0, 8)], [137, 80, 78, 71, 13, 10, 26, 10]);
  assert.ok(capture_id);
  // The 1x1 fixture cannot admit x=1. A rejected attempt also consumes the ID.
  await assert.rejects(client.click(1, 0, { capture_id }), { code: "INVALID_ACTION" });
  await assert.rejects(client.click(1, 0, { capture_id }), { code: "STALE_CAPTURE" });
});
