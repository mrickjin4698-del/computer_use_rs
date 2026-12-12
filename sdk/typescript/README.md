# Alice Computer for Node.js

Local ESM client for Node.js 20+. One `Computer` owns a persistent
`alice-computer-mcp` process over standard I/O. No runtime packages are required.

From the repository root, build the two Rust executables and SDK.

```sh
cargo build --locked --release -p alice-computer -p alice-computer-mcp
npm --prefix sdk/typescript ci --ignore-scripts
npm --prefix sdk/typescript run build
```

Run this ESM example from the repository root. It lists the tools and runs
a wait without opening a desktop session.

```js
import { Computer } from "./sdk/typescript/dist/index.js";

const computer = await Computer.connect();
try {
  console.log((await computer.tools()).map(t => t.name));
  const result = await computer.act([{ type: "wait", duration_ms: 0 }]);
  console.log(result.data.actions);
} finally {
  await computer.close();
}
```

For another project, run `npm pack` in `sdk/typescript`, install the resulting
tarball and import from `@alice-computer/sdk`. Pass `mcpPath` to `connect` if
the executable is outside `target/release` relative to the working directory.
The sidecar defaults to `alice-computer` next to the adapter. Set `sidecarPath`
to override it. On Windows the default paths include `.exe`.

## Use an isolated browser

Install Chromium, Chrome or Edge. To override auto-discovery, set
`ALICE_COMPUTER_BROWSER_PATH` to the absolute browser executable path before
starting the client. The following example launches a headless browser with
a fresh profile, visits a public page, and closes the browser and MCP process.

```js
import { Computer } from "./sdk/typescript/dist/index.js";

const client = await Computer.connect();
try {
  const { data: { target_id, tab_id } } = await client.browserPrepare({ allow_launch: true });
  const page = { target_id, tab_id };
  await client.browserNavigate({ ...page, url: "https://example.org/" });
  const { data: { snapshot } } = await client.getBrowserState({ ...page, max_elements: 64 });
  console.log(snapshot.refs.length, snapshot.truncated);
  await client.browserClose({ target_id });
} finally {
  await client.close();
}
```

- `getBrowserState({ target_id })` lists tabs. Pass `tab_id` to read a tab,
  optionally filtering with `query: "Search"`. Set `include_screenshot: true`
  for the tab's PNG in `result.png`.
- With a tab and query, add `wait_ms: 1500` (0–10000) to wait for matching
  outline text or controls. Check `result.data.wait?.timed_out` and
  `result.data.wait?.attempts`. The final snapshot includes the latest refs.
  A requested PNG is captured only once, at the end.
- `browserTab({ target_id, action: "new" })` returns a new `data.tab_id`.
  Use `browserTab({ target_id, action: "close", tab_id })` to close one tab.
- Pass a fresh `ref` from `snapshot.refs` with the same `target_id` and
  `tab_id` to `browserClick`, `browserType` or `browserPointer`. Select a
  unique match and check its `actions` first. For example, after reviewing
  a text box with the `type` action, call
  `await client.browserType({ ...page, ref: box.ref, text: "hello", replace: true })`.
- Supported pointer kinds are `hover`, `right_click`, `double_click`, `drag` and
  `scroll`. For scroll, specify a nonzero `delta_x` or `delta_y` in CSS pixels.
- `snapshot.coverage` counts visited `frames`, open `shadow_roots` and
  `skipped_frames`. Each ref has a `frame_depth` and `shadow_depth`.
  A skipped frame may contain controls missing from the snapshot.

Keep IDs within their originating session. Check the effect with a fresh
snapshot after each action. New snapshots and navigation invalidate old
references. Browser input uses the browser protocol. Desktop input through
`act` or `click` uses the configured `executionMode`.

### Wait for a stable control

`browserClick`, `browserType`, `browserPressKey` and `browserPointer` give the
referenced control up to 1000 ms by default to become stable and actionable.
Override `wait_ms` with 0–10000. Zero checks the current target immediately.
A replacement element requires a fresh snapshot.

```ts
const result = await client.browserClick({ ...page, ref: button.ref, wait_ms: 1500 });
console.log(result.data.wait?.attempts, result.data.wait?.elapsed_ms);
```

### Listen for tabs and HTTP requests

Start one listener per isolated browser before the operations of interest.
Omit `tab_id` for all tabs or supply it at start for one tab. Network metadata
is opt-in. This example reads one batch and drains any additional pages.

```ts
const { target_id } = page;
const start = await client.browserEvents({ target_id, action: "start", network: true });
try {
  await client.browserNavigate({ ...page, url: "https://example.org/" });
  let after = start.data.next_after;
  while (true) {
    const { data } = await client.browserEvents({ target_id, action: "read", after, limit: 64, wait_ms: 1000 });
    if (data.dropped || data.tabs_truncated || data.network_partial) console.warn("Incomplete event history");
    for (const event of data.events) {
      console.log(event.tab_id, event.kind, event.request_id, event.status);
    }
    after = data.next_after;
    if (!data.has_more) break;
  }
} finally {
  await client.browserEvents({ target_id, action: "stop" });
}
```

Use `next_after` for the next read. Reads are repeatable while the events
remain in the 512-entry buffer. `limit` is 1–256. Long polls block the
session. Set `wait_ms` between 0 and 10000 (default 0) and check `timed_out`.
Match network phases by `request_id`. Metadata can include the origin,
method, resource type and status. Where available, responses include
`from_disk_cache`, finished or failed requests include `duration_ms`, and
finished requests include `encoded_bytes`. Paths, query strings, headers and
bodies are excluded. Early requests in a newly opened tab may precede attachment.
Reconnecting ends the subscription.

### Read a region or the next page

Use `snapshot.content_refs` to find read-only regions. Pass a selected
`ref` as `scope_ref` in the same tab. You can filter that region and limit
the controls returned. A non-null `continuation` requests the next page with
the original scope, query and limit.

```ts
const sections = snapshot.content_refs.filter(r => r.name === "Results");
if (sections.length === 1) {
  const view = await client.getBrowserState({
    ...page, scope_ref: sections[0]!.ref, query: "Report", max_elements: 16,
  });
  const { continuation } = view.data.snapshot;
  if (continuation !== null) {
    const next = await client.getBrowserState({ ...page, continuation });
  }
}
```

Both options require `tab_id` and exclude `wait_ms`. A continuation accepts
only the tab identity and optional `include_screenshot`. Use the latest refs
after each read. If the page changes, start with a fresh snapshot.

Cross-origin iframe access requires a managed isolated browser. The host
sets `ALICE_COMPUTER_BROWSER_FRAME_ORIGINS` to comma-separated exact origins.
Review `origin` on the `iframe` content ref before entering it and check
`frame_origin` on the scoped snapshot.

### Type or press a key

The default `mode: "insert_text"` supports Unicode. Use `mode: "keystrokes"`
to send 1–256 printable ASCII characters as key events. The client never
falls back to text insertion. Select a focusable ref with the `press_key`
action for a named key.

```ts
await client.browserType({ ...page, ref: box.ref, text: "Report 1!", replace: true, mode: "keystrokes" });
const view = await client.getBrowserState(page);
const fields = view.data.snapshot.refs.filter(r => r.name === "Search" && r.actions.includes("press_key"));
if (fields.length === 1) {
  await client.browserPressKey({ ...page, ref: fields[0]!.ref, key: "Enter" });
}
```

Supported keys are `Enter`, `Tab`, `Shift+Tab`, `Escape`, `Backspace`, `Delete`,
`ArrowUp`, `ArrowDown`, `ArrowLeft`, `ArrowRight`, `Home`, `End` and `Space`.
Focus changes can interrupt typing. Check the page for partial input before
deciding how to proceed.

### Choose a profile

Choose one mode per browser. Close the current target before preparing another.

| `profile` | `allow_launch` | What `browserClose` does |
| --- | --- | --- |
| Omit it or pass `{ mode: "isolated_new" }` | `true` | Ends the browser process and removes its temporary profile |
| `{ mode: "isolated_named", name: "reports_1" }` | `true` | Ends the browser process and keeps the named profile |
| `{ mode: "existing" }` | `false` | Disconnects and leaves the external browser running |

To reuse an isolated profile across sessions, set `ALICE_COMPUTER_BROWSER_PROFILE_ROOT`
on the host to a private, existing directory. Names use 1–48 ASCII letters,
digits, hyphens or underscores, starting with a letter or digit. The profile
can retain cookies and signed-in sessions.

```ts
const { data: ready } = await client.browserPrepare({
  allow_launch: true, profile: { mode: "isolated_named", name: "reports_1" },
});
```

For `existing`, the host must explicitly authorize a dedicated loopback
debugging instance with `ALICE_COMPUTER_BROWSER_WS_ENDPOINT`. The SDK accepts
no endpoint argument. Review `ready.tabs` before acting. The returned
`tab_id` may differ from the foreground tab and `headless` is `null`.
If present, `ready.lifecycle` reports `process_ends_with_session` and
`profile_persists_after_session`.

### Use native input in a visible browser

For a dedicated interactive session, the host must grant
`ALICE_COMPUTER_BROWSER_DESKTOP=1` before starting the client. Request
`headless: false` on an isolated profile. Omit `headless` on existing instances.
The following example can switch foreground windows and send a native Tab key.

```ts
const { data: ready } = await client.browserPrepare({ allow_launch: true, headless: false });
const page = { target_id: ready.target_id, tab_id: ready.tab_id };
try {
  let { data: state } = await client.browserDesktop({ ...page, action: "inspect" });
  if (!state.active || !state.tab_visible) {
    state = (await client.browserDesktop({ ...page, action: "activate" })).data;
  }
  if (state.active && state.tab_visible) {
    await client.act([{ type: "keypress", keys: ["Tab"] }], {
      window_id: state.window_id, browser_target_id: state.target_id, browser_tab_id: state.tab_id,
    });
    await client.getBrowserState(page);
  }
} finally {
  await client.browserClose({ target_id: ready.target_id });
}
```

Always pass all three IDs to bind native input. `click` accepts them together
with a desktop `capture_id`. Use coordinates from that desktop PNG. Browser
screenshots use a different coordinate space. A binding requires a real input
action and a unique native window for the browser process. If selection or
window identity changes, inspect again before continuing. On Windows, this
native Tab key requires foreground input. Use browser actions for background
keyboard input.

### Reconnect explicitly

If the browser connection drops while the MCP session remains open, call
`const { data: ready } = await client.browserReconnect({ target_id })` once
you have resolved any pending dialog. All three modes require the same running
browser and endpoint. Replace all old IDs with the new `ready.target_id` and
selected tab from `ready.tabs`. Take a fresh snapshot to verify the page and
obtain new refs. The SDK never reconnects or replays input automatically.

### Select, drop and download files

File transfers require an isolated browser. Before starting the client, the
host grants directories independently with `ALICE_COMPUTER_BROWSER_UPLOAD_ROOT`
for file inputs, `ALICE_COMPUTER_BROWSER_DROP_ROOT` for drop zones and
`ALICE_COMPUTER_BROWSER_DOWNLOAD_ROOT` for downloads. Use absolute paths
inside the respective approved directories.

For an input with the `upload` action, select 1–32 files. Select more than
one only if `multiple` is true. The page can read the selected files.

```ts
const selected = await client.browserSetInputFiles({
  ...page, ref: uploadRef, files: [approvedFile],
});
const count = selected.data.file_count;
```

To drop files, review the site and choose one `drop_files` ref from a fresh
top-level snapshot. The receiving page can read 1–32 file copies immediately.
The example assumes one reviewed drop zone named `Drop reports` and an absolute
path `approvedDropFile` under the drop root.

```ts
const refs = (await client.getBrowserState(page)).data.snapshot.refs;
const zones = refs.filter(r => r.name === "Drop reports" && r.actions.includes("drop_files"));
if (zones.length !== 1) throw new Error("Expected exactly one reviewed drop zone");
const dropped = await client.browserDropFiles({ ...page, ref: zones[0]!.ref, files: [approvedDropFile] });
const fileCount = dropped.data.file_count;
const after = await client.getBrowserState(page);
```

`effect: "dispatched"` confirms event dispatch. Check the page for acceptance
before continuing. Avoid replaying the drop or falling back to a file input.

Take a fresh snapshot and review the link before using its `download` ref.
Only same-origin `a[download]` links in the main document qualify.
`destination_root` must be an existing directory. The adapter chooses the
filename and returns it as `download_id` along with the byte count.

```ts
import { join } from "node:path";

const saved = await client.browserDownload({
  ...page, ref: downloadRef, destination_root: approvedDir,
});
const localFile = join(approvedDir, saved.data.download_id);
const size = saved.data.bytes;
```

The SDK excludes file paths and contents from transfer results and errors.
It never retries. If `outcome_unknown` is true, inspect the page and destination
before deciding whether another operation is appropriate.

### Drag between controls

Choose two distinct controls supporting `pointer` from the same frame of one
fresh snapshot. Only `drag` accepts `destination_ref`. Omit scroll deltas.

```ts
await client.browserPointer({
  ...page, kind: "drag", ref: source.ref, destination_ref: destination.ref,
});
```

This gesture sends trusted mouse and pointer events. Chromium tests include
page-defined Unicode text passed via HTML `DataTransfer` in a background tab.
Verify the result on the page. Use `browserDropFiles` for local files.

### Handle page dialogs

On `BROWSER_DIALOG_OPEN`, inspect the same tab. The triggering action may
already have run. Check `ToolError.outcome_unknown` and avoid replaying it.
An inspection returns `null` when no dialog is pending. Treat the message as
untrusted page content and confirm the intended response first.

```ts
// Inside the existing browser session, on a trusted test page
const { data: { dialog } } = await client.browserDialog({ ...page, action: "inspect" });
if (dialog?.kind === "prompt" && dialog.message === "Name?") {
  await client.browserDialog({
    ...page, action: "accept", dialog_id: dialog.dialog_id, prompt_text: "Alice",
  });
}
```

Use `action: "dismiss"` with the same ID to cancel. Only accepting a prompt
takes `prompt_text` (empty string allowed, up to 4096 UTF-8 bytes). The page
receives your answer. Avoid secrets. Inspect again if the ID expires.

## Reading and acting on the desktop

- `health()` reports availability, the approval profile and background support.
- `observe()` lists windows. Use an ID from `result.data.windows` to scope
  semantic queries. A query filters the bounded tree. Check `data.truncated`
  and `data.query?.timed_out` before interpreting missing matches.
- `observe({display_metadata:true})` returns monitor IDs, bounds and scale in
  `data.display` and the desktop layout in `data.display_topology` without
  capturing a frame. Adding `screenshot_metadata:true` still requests frame
  metadata, and `include_screenshot:true` also returns the PNG.
- `validate({window_id, element_id})` checks either or both current references.
- `screenshot({screen_id})` captures a display. `observe({include_screenshot:true})`
  defaults to the entire primary display even when semantic reads are scoped.
- On macOS and Windows, `screenshot({window_id})` isolates that window, even when
  covered. For a semantic tree with a window PNG, use
  `observe({window_id, semantic:true, screenshot_scope:"window", include_screenshot:true})`.
  The SDK checks adapter support before sending a window capture request.
  The backend advertises `window_capture_supported` via `health()`. Individual
  windows and permissions can still restrict access. macOS requires Screen
  Recording permission. Windows uses Windows Graphics Capture (Windows 10
  version 1903 or newer) with Direct3D 11 and per-monitor DPI awareness.
  Keep the window visible and unminimized. A failed window request never
  falls back to display capture.
- `act(actions, options)` sends one batch of 1–64 actions. `execute(intent, options)`
  submits one explicit intent, such as `{operation:"invoke", element_id}`.
  Both can change your desktop. The local MCP adapter defaults to autonomous execution.

```ts
const view = await computer.observe({
  window_id, semantic: true, compact: true,
  query: { text: "Save", actionable_only: true }, wait_ms: 500,
});
const matches = view.data.semantic?.elements ?? [];
if (matches.length === 1) {
  await computer.validate({ window_id, element_id: matches[0]!.id });
}
```

Tool results expose the structured reply as `data`, decoded PNG bytes as
`png` when present and an optional `capture_id`. For a pointer action in PNG
pixels use `computer.click(x, y, { capture_id })` or pass the ID to `act`
with exactly one pointer action. The latest ID is session-bound, expires after
60 seconds and can be consumed by a failed attempt. Observe again if rejected.
For a window PNG, check `capture_scope === "window"` and `capture_window_id`
in `data.metadata` or `data.screenshot`. Its `capture_id` enforces
`background_only`, uses the PNG's pixel coordinates and keeps the follow-up
image scoped to the source window. Never substitute a display image if the
window could not be captured.

`connect({executionMode:"background_only"})` refuses takeover on macOS and
Windows. The default `background_preferred` uses foreground input on Windows
and can fall back to foreground input on macOS.
`takeover_only` requires the foreground. Each action call can explicitly
override the session setting via `execution_mode`.

`(await computer.health()).data.background_only_supported` reports backend support.
For strict Windows actions, select a visible, enabled, non-minimized window
owned by a process other than the foreground app. For each pointer action,
pass the latest window PNG's `capture_id` and use that image's pixel
coordinates. A window ID alone or a display capture cannot bind the action.
UI Automation element actions and file delivery do not need a `capture_id`.

A click requires a supported control pattern. Scrolling requires a scrollable
control. A drag can adjust a supported slider. For editable controls, use
`set_value` with an element ID. Moving the virtual pointer leaves the system
cursor in place. Subsequent window PNGs show the virtual pointer only in
the same session while the window, owning process, position and size match.

Unsupported actions, including raw keystrokes, fail without foreground input.
An app may still change focus itself. Inspect the result before continuing.

Requests run in order with a 45-second timeout per dispatched request
(`timeoutMs`). The SDK never retries. Inspect `ToolError.code`, `actions`,
`action_index`, `retryable` and `outcome_unknown` before deciding what to do.
`ToolError.data` may contain private desktop content. A lost response closes
the connection and cancels queued work. A `TransportError` with
`outcome_unknown` means input may already have been delivered.

## Send file copies to a running Windows app

Both methods require the target process to register and poll
[`WindowsFileReceiver`](../../alice-computer-use-runtime/examples/windows_background_fixture.rs)
on the window's UI thread with the trusted sidecar executable path. Select a
window of an inactive app. Before starting the driver, set these grants.

- `ALICE_COMPUTER_DESKTOP_FILE_ROOT` selects the approved directory. Supply
  1–32 absolute file paths under it.
- `ALICE_COMPUTER_DESKTOP_DROP_PIPE` must match the local receiver name for
  both actions. Use 1–128 ASCII letters, digits, underscores or hyphens,
  without a pipe path prefix.
- `ALICE_COMPUTER_DESKTOP_OPEN_APP` enables opening files for the specified
  absolute path to the target `.exe`. The receiver must also enable opening.

Choose one action. For a drop, aim at the registered control in physical
pixels from the top-left of the entire window, including its frame and title
bar. Window PNG coordinates work directly.

```ts
const files = [String.raw`C:\approved\report.txt`];
const dropped = await computer.dropFiles({ window_id, files, x: 120, y: 85 });
// To open a document instead, use await computer.openFiles({ window_id, files }).
```

The SDK only sends background requests and never retries. The receiver gets
temporary copies without moving the mouse or using the system clipboard.
Keep the session open until the receiver finishes reading. A verified drop
confirms acceptance by the control. Opening only confirms dispatch, so
`verification.verified` stays false. Check the receiver if the outcome is
unknown.

## Send file copies to a running macOS app

The host must set `ALICE_COMPUTER_DESKTOP_FILE_ROOT` before starting the driver.
Use 1–32 absolute paths under that directory. Select a window from
`await computer.observe()` whose app is running in the background. Both methods deny
foreground fallback, regardless of the connection default. The receiver gets
temporary copies. Keep the session open until the app finishes reading them.

For example, with `/approved` as the authorized root, ask the window's owner to
open a document. This requires the [macOS helper](../../macos-native-helper/README.md)
and a single running instance of a bundled app that supports the file type.
Set `ALICE_COMPUTER_DESKTOP_OPEN_APP` to the absolute path of its `.app`
bundle before starting the driver. Leave it unset to disable opening.

```ts
const opened = await computer.openFiles({ window_id, files: ["/approved/report.txt"] });
console.log(opened.data.verification.detail);
```

The helper uses `NSWorkspace.OpenConfiguration` with activation disabled.
The app chooses where to open the document and may change focus itself.
`verification.verified` is `false` because success confirms dispatch only.

For a specific control, the app must [register an AppKit view](../../macos-native-helper/README.md#register-a-drop-view)
with `AliceFileDrop`. Set `ALICE_COMPUTER_DESKTOP_DROP_SOCKET` to that receiver's
socket. Use macOS points from the top-left of the entire window, including the
title bar. For a window PNG, divide each pixel coordinate by its corresponding
`pixel_to_desktop_scale` component.

```ts
const dropped = await computer.dropFiles({
  window_id, files: ["/approved/report.txt"], x: 120, y: 85.5,
});
console.log(dropped.data.verification.verified);
```

`true` confirms that the view accepted the copy. Import may still be in progress.
The receiver uses a private named drag pasteboard, leaving the general clipboard
and mouse untouched. The SDK omits file paths from receipts and never retries.
If `outcome_unknown` is true, check the receiver before acting again.

## Tests

Run `npm test` in this folder for strict compilation and mock stdio tests.
From the repository root, `python3 scripts/test-sdks.py` also runs the real
Rust adapter against a synthetic sidecar. Neither suite sends desktop input.
