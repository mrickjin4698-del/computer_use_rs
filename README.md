# Alice Computer Use

[English](README.md) | [简体中文](README.zh-CN.md)

A security-oriented, model-agnostic computer-use runtime for Windows and macOS, written in Rust.

The project captures desktop observations, exposes native UI elements where the
platform backend supports them, executes semantic or pixel actions, and places a
policy/approval broker between an agent and native input injection. It can be
embedded through Rust APIs, run as a long-lived sidecar, or exposed as a local MCP
server.

> Status: experimental. The protocol and public Rust APIs may change before 1.0.

## Design goals

- Keep native desktop access outside the model-facing host process.
- Prefer semantic UI Automation actions over coordinate clicks.
- Bind element references to an observation generation to reject stale actions.
- Treat password fields, elevated windows, secure desktops, and user interference
  as explicit security boundaries.
- Require host-owned leases and approval policy before dispatching input.
- Keep screenshots and audit evidence bounded and opt-in.

## Workspace

| Crate | Purpose |
| --- | --- |
| `alice-computer-use-core` | Shared domain types, observations, actions, capabilities, and errors |
| `alice-computer-use-runtime` | Native display capture, window inspection, and input execution |
| `alice-computer-use-sidecar-protocol` | Length-delimited JSON RPC protocol used by the sidecar |
| `alice-computer-use-sidecar-client` | Host-side process and session client |
| `alice-computer-use-broker` | Leases, policy, approvals, interference detection, audit, and exactly-once dispatch |
| `alice-computer-browser` | Isolated Chromium process, CDP transport, tab and page references |
| `alice-computer-files` | Host-granted directories, private file copies and session limits for browser and desktop delivery |
| `alice-computer` | Long-lived native sidecar executable |
| `alice-computer-mcp` | Local stdio MCP server exposing the brokered tools |

The repository deliberately excludes the original application's Tauri adapter and
agent-specific prompt/tool integration. Applications are expected to own their
approval UI, lifecycle, and policy configuration.

## Platform support

Windows 10/11 and macOS are supported by the native runtime. The macOS runtime
provides display enumeration, per-display and cross-display virtual desktop PNG
capture, window metadata, background-preferred AX/PID input, Accessibility
window activation, and a CoreGraphics input activity monitor. The AXUIElement backend provides bounded semantic observation and
focus, invoke, value, toggle, selection, expansion, and range actions; the
portable scroll-into-view action remains an explicit capability gap.

Windows supports opt-in [background control](docs/windows-background.md) via
UI Automation and per-window images via Windows Graphics Capture. Use
`background_only` for a different process's inactive window. The default
Windows input path still uses the foreground.

On macOS, release builds can include the Swift native helper. It uses a stable
`com.alice.computer.native` app identity and designated requirement for TCC,
and ScreenCaptureKit for display capture, while Rust retains the broker,
coordinate contract, frame store, and CoreGraphics input path:

```text
cargo build --release -p alice-computer -p alice-computer-mcp
sh scripts/build-macos-native-app.sh release
```

The helper is discovered automatically beside the release binaries. On its
first display capture it requests Screen Recording and opens the matching System
Settings pane if macOS does not show a prompt. Grant the entry named `Alice
Computer Native`. If an older ad-hoc `AliceComputerNative` entry already
exists, remove and re-add it once after switching to this stable requirement;
deployments without the app bundle continue to use the CoreGraphics fallback.

Single-window capture only checks existing permission and never opens Settings.
Without the helper, the sidecar needs Screen Recording for capture. macOS
also requires Accessibility permission for input injection and Input Monitoring
permission for the Broker's user-activity monitor. If the activity monitor is
unavailable, Brokered side-effect actions fail closed while observation remains
available.

## Build and test

Install a current stable Rust toolchain, then run:

```text
cargo build --workspace
cargo test --workspace
```

The `capture_stdio` integration test uses a simulated sidecar and sends no input
to desktop applications.

The repository's interactive acceptance fixtures are examples and are not built
by the normal test command; run a specific fixture with
`cargo run --features interactive-e2e --example ...` on its supported desktop
platform.

For a release sidecar and MCP server:

```text
cargo build --release -p alice-computer -p alice-computer-mcp
```

The binaries will be written to `target/release/`.

## Python and TypeScript clients

The [Python 3.9+](sdk/python/README.md) and [Node.js 20+](sdk/typescript/README.md)
clients each keep one local MCP process alive with no third-party runtime
dependencies. Build the release binaries first. From the repository root,
run `python3 -m pip install ./sdk/python` to try this read-only example.

```python
from alice_computer import Computer

with Computer() as computer:
    view = computer.observe(display_metadata=True)
    print(len(view.data["windows"]), len(view.data["display"]))
```

For TypeScript run `npm --prefix sdk/typescript ci --ignore-scripts` followed by
`npm --prefix sdk/typescript run build`. Both clients expose `data`, `png` and
`capture_id`. A transport timeout closes the session. Recheck the UI before
deciding how to proceed after a lost action response.

With Node development dependencies installed, `python3 scripts/test-sdks.py`
tests both clients against the real adapter and a simulated sidecar. On an
unlocked, idle macOS desktop with Swift, Accessibility and Input Monitoring,
the opt-in `python3 scripts/test-macos-ax.py` opens two same-title test windows.
It invokes the right-hand test button, checks both windows, the foreground app
and the cursor, then closes the fixture. It takes no screenshots.

With a release build, the Swift helper and Screen Recording permission, two
more opt-in tests capture only their own windows. Keep the desktop idle while
they check the foreground application and real cursor position.

- `python3 scripts/test-macos-window.py` checks fully overlapping windows with the same title, stale coordinates after a move, the lower button callback and the resulting PNG.
- `python3 scripts/test-macos-gestures.py` checks the menu callback, horizontal and vertical sliders, bidirectional scrolling on both axes, rejection across controls and no replay after an uncertain write.

On an idle, unlocked desktop, run `sh scripts/build-macos-native-app.sh release`
and `python3 scripts/test-macos-files.py`. Two fixture processes check file
contents, delivery callbacks, cleanup, foreground ownership, cursor position
and the general clipboard change count.
Add `--include-open` to test document opening. The fixture may become active.
The script distinguishes inactive dispatch from an unknown outcome after
activation and checks that the app received exactly one open request.

For a separate manual concurrency check, run `python3 scripts/test-macos-concurrency.py --run`
from a terminal with Accessibility and Input Monitoring access. Click the blue
test area. Once the test starts, tap A and scroll or click in it for about ten
seconds. Stop input at the end message before closing the window. The test checks
hardware event attribution, foreground ownership and twelve background button
callbacks in a second process. It counts events without recording typed text,
taking screenshots or generating system input.

## Native browser control

Following [Cua Driver's browser workflow](https://cua.ai/docs/cua-driver/guides/browsers),
the Rust driver uses the Chrome DevTools Protocol (CDP) independently of
the desktop sidecar, screen recording and system input. Each MCP connection
can bind one instance at a time. The default is a new disposable headless browser.
The optional desktop bridge requires a visible isolated window and the native sidecar.

For browser-only use, run `cargo build --locked --release -p alice-computer-mcp`.
The adapter checks standard install locations for Chrome, Edge, Chromium and
Brave. Alternatively set `ALICE_COMPUTER_BROWSER_PATH` to the absolute path
of a trusted executable before starting the client. On macOS use the binary
inside `.app/Contents/MacOS/`. Tools cannot specify a profile directory,
debugging endpoint or process arguments.

With the Python SDK installed, this example opens a public example page and
looks for a link.

```python
from alice_computer import Computer

with Computer() as computer:
    ready = computer.browser_prepare(allow_launch=True).data
    page = {"target_id": ready["target_id"], "tab_id": ready["tab_id"]}
    try:
        computer.browser_navigate(**page, url="https://example.org/")
        view = computer.get_browser_state(**page, query="link", wait_ms=2000)
        print(view.data["snapshot"]["outline"])
    finally:
        computer.browser_close(target_id=ready["target_id"])
```

| MCP tool | Usage |
| --- | --- |
| `browser_prepare` | Choose a profile mode to obtain a `target_id`, initial `tab_id`, tab list and `lifecycle`. |
| `browser_reconnect` | Supply the original `target_id` to reconnect to the running instance and get new target and tab IDs. |
| `browser_events` | Start, read or stop a subscription for one or all tabs. HTTP(S) metadata is optional. |
| `browser_desktop` | Use `inspect` to locate the native window of a visible isolated browser or `activate` to select a tab. |
| `get_browser_state` | Pass only `target_id` to list tabs. Add `tab_id` for the outline, action `refs`, read-only `content_refs` and traversal `coverage`. Set `include_screenshot=true` for a PNG of the full tab viewport. |
| `browser_navigate` | Navigate one tab to an HTTP(S) URL without embedded credentials. Prior references expire. |
| `browser_click`, `browser_type` | Use a target, tab and current `ref`. For typing supply `text` and optionally `replace=true`. The default `mode=insert_text` supports Unicode. Select `mode=keystrokes` for 1–256 printable ASCII characters. |
| `browser_press_key` | Focus a `press_key` ref and send a single `key`. Supports Enter, Tab, Shift+Tab, Escape, Backspace, Delete, the four arrow keys, Home, End and Space. |
| `browser_pointer` | Set `kind` to `hover`, `right_click`, `double_click`, `scroll` or `drag`. Scroll deltas are CSS pixels and at least one must be nonzero. Document refs support scrolling only. |
| `browser_dialog` | Use `action=inspect` with the target and tab to get `dialog` or null. For `accept` or `dismiss`, pass the exact `dialog_id`. Only accepting a prompt permits `prompt_text` (up to 4096 UTF-8 bytes). |
| `browser_set_input_files` | Pass `files` and a ref supporting `upload`. The page can read the files immediately. Returns `file_count`. |
| `browser_drop_files` | Drop approved copies of `files` on a main-document ref supporting `drop_files`. Returns the dispatched `file_count`. Verify receipt on the page. |
| `browser_download` | Pass `destination_root` and a ref supporting `download`. Returns the generated filename `download_id` and byte count `bytes`. |
| `browser_tab`, `browser_close` | Use `action=new` to create a blank tab or `action=close` with `tab_id` to close one. Use `browser_close` to end the binding. |

### Browser reuse

The host sets grants via environment variables before starting MCP.

| `browser_prepare` profile | `allow_launch` | On close or disconnect |
| --- | --- | --- |
| Omitted or `{"mode":"isolated_new"}` | `true` | Exit the process and remove the temporary profile |
| `{"mode":"isolated_named","name":"research"}` | `true` | Exit the process and retain the named profile for reuse |
| `{"mode":"existing"}` | `false` | Detach and leave the host's browser running |

Named profiles require `ALICE_COMPUTER_BROWSER_PROFILE_ROOT` to point to
an existing, private absolute directory. On Unix it must belong to the
current user with no group or other permissions, for example mode `0700`.
On Windows provision a private ACL. Use 1–48 ASCII letters, digits, hyphens
or underscores starting with a letter or digit. A lock prevents concurrent
launches of the same name. Cookies and site storage can persist, subject to
site expiration. Refresh all IDs and refs on reconnect.

For an existing instance, the host supplies `ALICE_COMPUTER_BROWSER_WS_ENDPOINT`
in the form `ws://127.0.0.1:<port>/devtools/browser/<uuid>` for an explicitly
authorized, dedicated browser. The driver does not search for profiles or
enable debugging. The grant covers the instance's tabs. Select the intended
tab from `tabs` before operating. The initial `tab_id` need not be foreground.

If the CDP connection drops while MCP stays connected, use `browser_reconnect`
with the old `target_id`. The driver contacts the original endpoint only.
It never relaunches the browser or replays input. On success, all old IDs,
refs and cursors expire. Select the intended tab from the new list and check
the page for possible effects of an interrupted operation. Resolve any open
dialog before reconnecting. If the browser exits, its endpoint changes or
the MCP process ends, start a new session.

### Tab events and HTTP requests

Start one subscription per isolated browser. Pass `tab_id` to monitor one page
or omit it to include new tabs. The default stream reports `tab_opened`,
`tab_changed` (URL or title) and `tab_closed`. With `network=true`, group
`request`, `response`, `finished` and `failed` by `request_id`. An HTTP 404
can finish successfully at the transport layer. Inspect `status` as well.

Inside the active session above, monitor a navigation and drain the current queue.

```python
target = page["target_id"]
stream = computer.browser_events(target_id=target, action="start", network=True).data
try:
    computer.browser_navigate(**page, url="https://example.org/")
    after = stream["next_after"]
    while True:
        batch = computer.browser_events(target_id=target, action="read", after=after, wait_ms=1000).data
        if batch["dropped"] or batch["tabs_truncated"] or batch["network_partial"]:
            print("Incomplete event history")
        for event in batch["events"]:
            print(event["tab_id"], event["kind"], event.get("request_id"), event.get("status"))
        after = batch["next_after"]
        if not batch["has_more"]:
            break
finally:
    computer.browser_events(target_id=target, action="stop")
```

- The latest 512 events are repeatable. Read 1–256 records with `limit`
  (default 64). Pass `after=next_after` on the next read. A stale cursor
  reports the number of missed events in `dropped`. Stop or reconnect clears the stream.
- `wait_ms` defaults to 0 and allows up to 10000. A long poll occupies the MCP
  connection. Check `timed_out`. An empty queue does not establish network idle.
- The network stream exposes origins, methods and resource types. Where available
  it includes `status`, `from_disk_cache`, `duration_ms` and `encoded_bytes`.
  Paths, query strings, headers and bodies are excluded. Early traffic in a
  newly opened tab can precede attachment. Check `tabs_truncated` and
  `network_partial` for known gaps. External instances cannot subscribe.

### Using a browser window with the native desktop

Build both binaries and set `ALICE_COMPUTER_BROWSER_DESKTOP=1` in the host
before starting MCP. Pass `headless=False` to `browser_prepare(allow_launch=True)`
for a visible isolated window. The default remains headless. Omit `headless`
when attaching to an existing instance, which has no desktop bridge.

1. Call `browser_desktop(**page, action="inspect")` to locate the native window.
   Explicit `activate` selects a tab and may change the foreground. Check
   `tab_visible` and `active` separately.
2. Supply `window_id`, `browser_target_id` and `browser_tab_id` together to
   `computer_use`. Each input checks the process, window and tab. Global
   desktop shortcuts are refused. Use desktop screenshot pixels for pointer
   actions and keep all waypoints inside the window. Native permissions,
   the desktop lease and execution mode still apply.
3. After activation or a native action, call `get_browser_state` for fresh refs
   and verify the effect. Inspect again if the window is ambiguous or the tab
   becomes hidden. Never replay an interrupted action automatically.

See the [Python](sdk/python/README.md#use-native-input-in-a-visible-browser)
and [TypeScript](sdk/typescript/README.md) examples. On an idle interactive
desktop, `python3 scripts/test-browser.py --desktop` opens an isolated test
window, switches tabs and sends test text. macOS requires Accessibility access.

### File transfers

The two isolated modes support separate host grants. File tools are disabled
when attached to an external instance.

- `ALICE_COMPUTER_BROWSER_UPLOAD_ROOT` grants access to files for input controls. Multiple selections require a `multiple` input.
- `ALICE_COMPUTER_BROWSER_DROP_ROOT` grants a separate directory for file drops. A zone in the main document or its open shadow DOM must declare `ondrop`, `ondragover` or `aria-dropeffect="copy"`. The page must call `preventDefault()` on `dragover` and allow `copy`. The driver waits for stability and checks the hit node and bounds before each phase. It stops if the target declines, moves or changes. Never replay an interrupted drop automatically.
- `ALICE_COMPUTER_BROWSER_DOWNLOAD_ROOT` grants an existing directory. Use its absolute path or an existing subdirectory for `destination_root`. The driver accepts main-document, same-origin `a[download]` links up to 32 MiB per file. A mismatched final URL prevents delivery. Use `download_id` to locate the result. The driver ignores suggested filenames and never overwrites an existing destination.

For selections and drops, supply 1–32 absolute paths to regular files per call.
The browser session can stage up to 128 files and 64 MiB across both operations.
Interrupted transfers with an unknown outcome still count toward this limit.
Review the site and selected content first. The page can read files immediately.
Give selections, drops, downloads and profiles separate private directories. See the
[Python examples](sdk/python/README.md) and [TypeScript examples](sdk/typescript/README.md).

### Snapshots and actions

Choose a unique control with the intended action in `actions`. Refresh
references after each snapshot or input attempt on that tab. The driver
rejects replaced, obscured and cross-tab targets. For an offscreen control,
scroll using the `document` ref from an unfiltered snapshot, then read again.
Check the page after `effect=dispatched` to verify the result. Avoid automatic
replay following a timeout.

Click, type, key and pointer actions wait up to 1000 ms by default for three
matching samples at least 20 ms apart. The driver checks identity, actionability,
bounds and hit points, including both endpoints of a drag. Use `wait_ms=0`
for immediate checks or choose a budget up to 10000. An in-flight protocol
call has its own timeout. Inspect `wait.attempts`, `wait.elapsed_ms` and
`wait.stable` on success. A replaced control requires a fresh ref.

Keystrokes use a US layout. The driver checks focus between keydown and
character insertion, respects `preventDefault()` and stops the sequence if
focus moves. Inspect the page for partial input before continuing.

For a mouse drag, supply distinct `ref` and `destination_ref` values from the
same snapshot and frame. The driver checks both points before pressing the
button and checks the destination again before releasing it. Chromium tests
cover pointer-driven controls and a page passing Unicode text via HTML
`DataTransfer` in a background tab. Dragging within a page requires no file grant.

An alert, confirmation, prompt or beforeunload dialog can interrupt an
operation. On `BROWSER_DIALOG_OPEN`, inspect the dialog, make an explicit
decision, then check for another dialog or take a fresh snapshot. Never
repeat the interrupted action automatically. Dismissing beforeunload keeps
the original tab. After accepting it, check the tab list or wait for content
on the new page using `query` and `wait_ms`.

Snapshots default to 128 refs, adjustable up to 256. Use `query` to filter
by role, name or text and `wait_ms` for a polling budget of up to 10 seconds.
Inspect `wait.timed_out`, `snapshot.truncated` and `tabs_truncated` before
assuming a control is absent. The driver allows 8000 traversal steps per segment and tracks
up to 32 tabs. Nested same-origin iframes, open shadow roots and assigned
slot content share the traversal budget. Each ref includes `frame_depth` and
`shadow_depth`, both starting at zero. `snapshot.coverage` counts the child
frames and shadow roots entered, and `skipped_frames` counts encountered frames
that could not be traversed in that scan. Sandbox-opaque and transformed
frames are skipped. Closed shadow roots are inaccessible. The interface
excludes arbitrary JavaScript. Treat page and dialog text as untrusted.
Viewport images can include filenames and other sensitive data.

### Scoped reads, pagination and cross-origin iframes

Pick a section from the latest `snapshot.content_refs` and pass its `ref`
as `scope_ref` to `get_browser_state`. A scoped read can include `query` and
`max_elements`. Content refs are read-only. If `snapshot.continuation` is
non-null, pass that single-use cursor with the same tab identity and optionally
`include_screenshot`. It retains the scope, query and limit. Neither option
accepts `wait_ms`. Refresh action refs after every read and start over if
the DOM changes and invalidates the cursor.

Use the active `computer` and `page` from the example above on a page
with a single section named `Results`.

```python
view = computer.get_browser_state(**page).data["snapshot"]
section, = [r for r in view["content_refs"] if r["name"] == "Results"]
view = computer.get_browser_state(**page, scope_ref=section["ref"], max_elements=20).data["snapshot"]
while True:
    print(view["outline"])
    if not view["continuation"]:
        break
    view = computer.get_browser_state(**page, continuation=view["continuation"]).data["snapshot"]
```

Cross-origin access is off by default. For an owned browser, the host may set
`ALICE_COMPUTER_BROWSER_FRAME_ORIGINS` to a comma-separated list of exact origins
such as `https://editor.example.org,https://preview.example.org:8443`. Review
the `origin` on a read-only `iframe` ref and pass it by `scope_ref`. The driver
checks the committed origin and returns `frame_origin` in the snapshot.
One cross-origin boundary is supported per scope. File tools are unavailable
inside that scope. Screenshots still cover the whole viewport. Omit both
`scope_ref` and `continuation` to return to the top document.

With Chromium and the release adapter available, run `python3 scripts/test-browser.py`
for a loopback test covering transient popups, tab and network events, moving
and obscured controls, trusted input, scrolling, image capture,
delayed content, nested controls, dragging, dialogs, stale references,
named storage, attachment, detachment, transfers, keyboard input, cross-origin
frames, pagination and explicit recovery after a lost click reply. It connects only to
the test instances it creates.
`ALICE_COMPUTER_MCP_REQUIRE_APPROVAL=1`
blocks automatic browser launch and input. Closing the browser or MCP connection
normally removes the temporary profile. Forced termination can leave a browser
process or temporary files behind.

## MCP server

Build both binaries, then start:

```text
target/release/alice-computer-mcp --sidecar target/release/alice-computer
```

The MCP server communicates over stdio. Keep stdout reserved for protocol frames;
diagnostics are written to stderr.
Requests are limited to 4 MiB per line. Put tool arguments in `params.arguments`.
Unknown argument keys are rejected. Upgrade both binaries together for
`display.topology` support.

The MCP adapter and sidecar start the native desktop runtime lazily. A missing
display returns a structured health error and can be retried without restarting
the MCP stdio process. Capture and input permissions are checked separately. A
wait-only `computer_use` batch does not start a desktop session or enumerate
windows.

The server exposes observation and action tools. For a Codex/Computer Use-style
loop, call `computer_use` with an `actions` array containing `click`,
`double_click`, `scroll`, `type`, `wait`, `keypress`, `drag`, `move`, or
`screenshot`. Pointer coordinates are pixels in one current screenshot frame.
The default is automatic: pointer batches and explicit `screenshot` actions
return an image, while keyboard/text-only batches stay compact. Set
`include_screenshot=true` or `false` to force the behavior.

### Find an element or wait for it

`computer_observe` lists windows by default. Pass `{"display_metadata":true}`
to add `display` and `display_topology` without capturing pixels. Use a current
window ID to search the bounded accessibility tree.

```json
{"window_id":"<window_id>","semantic":true,"compact":true,"query":{"text":"Save","actionable_only":true},"wait_ms":1500}
```

- All query conditions must match. `role` is the exact platform role, such as
  `AXButton` on macOS. `text` matches a substring of the name, text summary or
  value summary. Both ignore case. `actionable_only` requires an enabled,
  onscreen element with focus support or a semantic action.
- By default the adapter reads once. With `wait_ms` (0–10000) it polls at
  roughly 100 ms intervals until a match or timeout. A native call in progress
  can outlast the budget. Inspect `query.matched_count`, `query.scanned_count`,
  `query.timed_out` and `truncated`. A truncated tree may omit the target.
- `compact` omits null element fields, child lists and false capability flags,
  retaining state, bounds and parent references. A filtered list may omit
  parents. Pass `semantic.elements[i].id` as `element_id`. Only use IDs from
  the latest generation. `computer_validate` checks ownership when supplied
  with both `window_id` and `element_id`.

### Act on an observed image

The workflow follows [Cua Driver's observation and targeting model](https://cua.ai/docs/cua-driver/concepts/how-cua-driver-works)
using Alice's own MCP tools and broker. Call `computer_observe` with `{}` to list
windows. Use a current window ID in a second `computer_observe` call.

```json
{"window_id":"<window_id>","semantic":true,"include_screenshot":true}
```

This returns the scoped accessibility tree and a PNG of the **entire primary
display**. The reads are sequential, so the UI can change between them. Other
windows may be visible. Omit `include_screenshot` for tree-only observation.
Use `screenshot_metadata=true` alone to capture frame geometry without encoding a PNG.

On macOS and supported Windows desktops, request just the target window with
`screenshot_scope="window"` on `computer_observe`.

```json
{"window_id":"<window_id>","semantic":true,"screenshot_scope":"window","include_screenshot":true}
```

For just the PNG, call `computer_screenshot` with `{"window_id":"<window_id>"}`.
Choose either `window_id` or `screen_id`. The window must still be listed on
the current desktop. Failed captures never substitute a display image.
Check `capture_scope="window"` and `capture_window_id`. The image includes
the window's title bar. Convert desktop bounds to image pixels on each axis
with `(desktop_position - desktop_origin) × pixel_to_desktop_scale`.

Prefer `computer_execute` with an observed `element_id`. For a visual target, pass
`structuredContent.screenshot.capture_id` to `computer_use`. This macOS example
moves the virtual cursor. Use the actual capture reference and image coordinates.

```json
{"capture_id":"<capture_id>","execution_mode":"background_only","actions":[{"type":"move","x":120,"y":80}]}
```

- A `capture_id` binds one pointer action to the latest returned image and its
  `capture_window_id`. It expires 60 seconds after capture starts. Intervening
  input invalidates it. Window or foreground changes, frame eviction, display
  changes, restarts and user interference can block dispatch. Observe again
  after `STALE_CAPTURE`. Content inside a window can still change independently.
- A window PNG's `capture_id` enforces `background_only`. A mismatched
  `window_id` or `takeover_only` is rejected. The follow-up image stays on the
  source window. Passing just `window_id` without the capture ID retains
  display coordinates. On Windows strict pointer actions require a window
  capture ID. On macOS, when a sibling window of the same app covers the
  target, a single left click requires a unique enabled direct child button
  at the point. Prefer an `element_id` for more complex controls.
- For another display, use `computer_screenshot` with `screen_id` and read
  `structuredContent.metadata.capture_id`. The action uses that display's
  original frame and the follow-up PNG stays on the same display. An image
  without a target has no capture reference. Omitting `capture_id` retains the
  fresh primary-display capture path. Keep `frame_id` for diagnostics.
- Batches validate action arguments and coordinates before dispatch. A batch
  has no rollback. On failure, inspect `structuredContent.actions` for progress,
  including when the final PNG failed. A `performed` event was dispatched.
  If `verified=false` or the outcome is unknown, observe before repeating it.

### Delivery and approvals

| `execution_mode` | Behavior |
| --- | --- |
| `background_preferred` (default) | macOS prefers AX, PID delivery and a virtual cursor, with a foreground fallback. Windows retains foreground execution. |
| `background_only` | Prevents driver activation, global input and real-pointer takeover on macOS and Windows. Unsupported actions such as desktop shortcuts and cross-control drag and drop return `BACKGROUND_UNAVAILABLE`. |
| `takeover_only` | Uses the legacy foreground path. |

On Windows, use a fresh UI Automation element for invoke, toggle, selection,
expand/collapse, value, range or scroll-into-view. Use `set_value` for text.
A window frame supports virtual movement, a single left click on a supported
control, a two-point slider adjustment or one-axis scrolling. Movement draws
a marker without triggering hover. File delivery requires an application
receiver for both open and drop. See [Windows setup and tests](docs/windows-background.md).
An application can still open a dialog or activate itself. Reobserve after
an uncertain result.

On macOS ordinary keyboard and text actions follow the observed process.
Pointer actions bind to a window. When global delivery is allowed, desktop
shortcuts such as `⌘Tab` and `⌘Space` can rebind subsequent actions to another
foreground app. The app itself can still open a dialog or change focus.
Permission failures, stale coordinates and uncertain background delivery
do not trigger automatic foreground replay.
The macOS backend rejects ambiguous window matches and replaced controls.
An AX write timeout invalidates the old references. Observe again to check
the outcome.

- A single right click uses `AXShowMenu` when advertised. Successful dispatch
  still needs a separate check for menu visibility.
- A two-point left drag can adjust one writable horizontal or vertical
  `AXSlider` or `AXScrollBar`. Start at the current thumb. For a scroll bar,
  end on its page-up or page-down track. The driver writes `AXValue` once,
  then verifies the result. A mismatch leaves the outcome unknown. Freehand
  drawing has no strict background route. File delivery uses separate actions.
- Strict background actions can overlap input to a different foreground app
  when the monitor attributes all relevant hardware events to that process and
  both windows retain their identity and geometry. PID-based keyboard delivery
  also requires a single visible target window for this exception. When event
  attribution is missing the usual interference checks apply. Reobserve if a
  conflict is detected after dispatch.

`computer_health` reports input monitor availability, the approval profile and
platform support for strict background delivery. `window_capture_supported`
indicates backend support. Screen Recording still requires a separate grant.

On macOS, display-mode pixel dimensions are used for `DisplayPhysical` scaling,
while each captured frame reports its actual image backing scale. This keeps
Retina and downsampled displays consistent when converting screenshot pixels to
Quartz desktop coordinates.

Each `computer_use` call is limited to 64 actions. In stdio MCP mode both
`computer_use` and `computer_execute` default to an Autonomous broker profile
because stdio cannot service an approval-resume UI. Set
`ALICE_COMPUTER_MCP_REQUIRE_APPROVAL=1` to restore the Conservative approval
profile at startup. A request that needs approval stops at `APPROVAL_REQUIRED`.
Foreground, frame freshness, target security, desktop leases, and
user-interference checks remain active in either mode. Only connect this MCP
server to a trusted local agent, and keep human confirmation in the agent layer
for login, payment, deletion, and other consequential actions.

### Background file delivery on macOS

Before launching MCP, set `ALICE_COMPUTER_DESKTOP_FILE_ROOT` to a private
directory containing only approved files. Browser grants are independent.
Select a visible window of a different, inactive app with `computer_observe`.
Pass 1–32 absolute paths to regular files. Symlinks and multiply linked files
are refused. Each desktop session can retain up to 128 copies totalling 64 MiB.
Keep the session open until the recipient finishes reading the copies.

| `computer_execute` operation | Destination and receipt |
| --- | --- |
| `open_files` | Disabled by default. Set `ALICE_COMPUTER_DESKTOP_OPEN_APP` to the absolute path of a trusted `.app` with a single running instance. The app selects its own window and may activate itself. Launch Services confirms dispatch with `verified=false`. Check the result separately. |
| `drop_files` | A view registered with [AliceFileDrop](macos-native-helper/README.md). Configure `ALICE_COMPUTER_DESKTOP_DROP_SOCKET` on the host. Measure `x` and `y` in macOS points right and down from the whole window's top left, including the title bar. A receipt with `verified=true` confirms acceptance by the view. An asynchronous import may still be pending. |

For example, send a copy to a registered view with these `computer_execute` arguments.

```json
{"intent":{"operation":"drop_files","target_window_id":"<window_id>","files":["/approved/report.txt"],"x":180,"y":135},"strategy":"pixel_only","execution_mode":"background_only","fallback_policy":"deny"}
```

For app-level dispatch, change `operation` to `open_files` and omit `x` and `y`.
Neither operation moves the real pointer, changes the general clipboard or
retries in the foreground. Apps can still activate themselves or open dialogs.
`open_files` retains the ordinary input interference checks. Leave it disabled
if a focus change would be disruptive.
Check the recipient after a lost receipt or unknown outcome. Arbitrary third-party
controls without a receiver cannot accept a targeted drop through this API.
For websites use `browser_drop_files`.

## Security model

Computer-use software can control the logged-in desktop. Do not expose the sidecar
or MCP process to an untrusted network, and do not bypass the broker in production.

Important protections implemented here include:

- stale frame and stale UI element rejection;
- protected/elevated target classification;
- password-control redaction and value-setting denial;
- foreground-window and generation verification;
- short-lived desktop leases;
- human input/interference detection;
- policy-based approval decisions;
- bounded audit metadata without raw Windows security tokens.

See [SECURITY.md](SECURITY.md) before integrating the project.

## Repository origin

This repository is extracted from Project Alice's independently implemented
computer-use subsystem. The browser driver is implemented in this repository.
It contains no OpenAI, Anthropic or Tauri source code. Third-party Rust
dependencies remain governed by their own licenses.

## License

Licensed under the Apache License, Version 2.0. See [LICENSE](LICENSE).
