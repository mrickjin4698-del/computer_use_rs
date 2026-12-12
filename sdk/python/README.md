# Alice Computer for Python

Python 3.9+ with no third-party runtime dependencies. From the Rust workspace root run
`cargo build --release -p alice-computer -p alice-computer-mcp`, then
`python3 -m pip install ./sdk/python` or set `PYTHONPATH=sdk/python`.
The Python package uses the local binaries under `target/release/`. From another
directory pass absolute paths as `Computer(mcp_path=..., sidecar_path=...)`.

## Use an isolated browser

Install Chromium, Chrome or Edge. If auto-discovery fails, set
`ALICE_COMPUTER_BROWSER_PATH` to the absolute executable path before starting
the client. By default, `browser_prepare` launches a headless browser with a fresh profile.
This example visits a public page, counts the available controls and closes
the isolated browser.

```python
from alice_computer import Computer

with Computer() as computer:
    ready = computer.browser_prepare(allow_launch=True).data
    target, tab = ready["target_id"], ready["tab_id"]
    try:
        computer.browser_navigate(target_id=target, tab_id=tab, url="https://example.org/")
        view = computer.get_browser_state(target_id=target, tab_id=tab, max_elements=64)
        snapshot = view.data["snapshot"]
        print(len(snapshot["refs"]), snapshot["truncated"])
    finally:
        computer.browser_close(target_id=target)
```

- `get_browser_state(target_id=target)` lists tabs. Include `tab_id` for a
  snapshot, optionally filtering with `query="Search"` or requesting the tab's
  PNG via `include_screenshot=True`. Read the image from `view.png`.
- With a tab and query, add `wait_ms=1500` (0–10000) to wait for matching
  outline text or controls. Check `view.data["wait"]["timed_out"]` and
  `view.data["wait"]["attempts"]`. The reply contains the latest snapshot.
  A requested PNG is captured only once, at the end.
- `browser_tab(target_id=target, action="new")` returns a new `data["tab_id"]`.
  Pass that ID as `tab_id` with `action="close"` to close just that tab.
- Pass `target_id`, `tab_id` and a current `ref` to `browser_click`,
  `browser_type` or `browser_pointer`. Select a unique match and check
  `actions` first. For example, after reviewing a text box with the
  `type` action, call `computer.browser_type(target_id=target, tab_id=tab,
  ref=box["ref"], text="hello", replace=True)`.
- Pointer kinds are `hover`, `right_click`, `double_click`, `drag` and `scroll`.
  A scroll requires a nonzero `delta_x` or `delta_y` in CSS pixels.
- `snapshot["coverage"]` counts visited `frames`, open `shadow_roots` and
  `skipped_frames`. Inspect `frame_depth` and `shadow_depth` on each ref.
  A skipped frame can contain controls missing from the snapshot.

Keep all IDs in the originating session. Take another snapshot after each
action to check the effect and obtain fresh references. Navigation and new
snapshots invalidate previous references. A lost response can leave
`outcome_unknown=True`. The SDK never replays input. Browser actions use
the browser protocol. Desktop input through `act` or `click` uses the configured
`execution_mode`.

### Wait for a stable control

`browser_click`, `browser_type`, `browser_press_key` and `browser_pointer`
allow up to 1000 ms by default for the referenced control to become stable
and actionable. Override `wait_ms` with 0–10000. Zero checks the current
target immediately. A replacement element requires a fresh snapshot.

```python
result = computer.browser_click(**page, ref=button["ref"], wait_ms=1500)
if "wait" in result.data:
    print(result.data["wait"]["attempts"], result.data["wait"]["elapsed_ms"])
```

### Listen for tabs and HTTP requests

Start one listener per isolated browser before the operations of interest.
Omit `tab_id` for all tabs or supply it at start for one tab. Network metadata
is opt-in. This example reads one batch and drains any additional pages.

```python
start = computer.browser_events(target_id=target, action="start", network=True).data
try:
    computer.browser_navigate(target_id=target, tab_id=tab, url="https://example.org/")
    after = start["next_after"]
    while True:
        batch = computer.browser_events(
            target_id=target, action="read", after=after, limit=64, wait_ms=1000
        ).data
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

Use `snapshot["content_refs"]` to find read-only regions. Pass a selected
`ref` as `scope_ref` in the same tab. You can filter that region and limit
the controls returned. A non-null `continuation` requests the next page with
the original scope, query and limit.

```python
page = {"target_id": target, "tab_id": tab}
section, = [item for item in snapshot["content_refs"] if item["name"] == "Results"]
view = computer.get_browser_state(**page, scope_ref=section["ref"], query="Report", max_elements=16)
cursor = view.data["snapshot"]["continuation"]
if cursor is not None:
    view = computer.get_browser_state(**page, continuation=cursor)
```

Both options require `tab_id` and exclude `wait_ms`. A continuation accepts
only the tab identity and optional `include_screenshot`. Use the latest refs
after each read. If the page changes, start with a fresh snapshot.

Cross-origin iframe access requires a managed isolated browser. The host
sets `ALICE_COMPUTER_BROWSER_FRAME_ORIGINS` to comma-separated exact origins.
Review `origin` on the `iframe` content ref before entering it and check
`frame_origin` on the scoped snapshot.

### Type or press a key

The default `mode="insert_text"` supports Unicode. Use `mode="keystrokes"`
to send 1–256 printable ASCII characters as key events. The client never
falls back to text insertion. Select a focusable ref with the `press_key`
action for a named key.

```python
computer.browser_type(**page, ref=box["ref"], text="Report 1!", replace=True, mode="keystrokes")
refs = computer.get_browser_state(**page).data["snapshot"]["refs"]
field, = [r for r in refs if r["name"] == "Search" and "press_key" in r["actions"]]
computer.browser_press_key(**page, ref=field["ref"], key="Enter")
```

Supported keys are `Enter`, `Tab`, `Shift+Tab`, `Escape`, `Backspace`, `Delete`,
`ArrowUp`, `ArrowDown`, `ArrowLeft`, `ArrowRight`, `Home`, `End` and `Space`.
Focus changes can interrupt typing. Check the page for partial input before
deciding how to proceed.

### Choose a profile

Choose one mode per browser. Close the current target before preparing another.

| `profile` | `allow_launch` | What `browser_close` does |
| --- | --- | --- |
| Omit it or pass `{"mode": "isolated_new"}` | `True` | Ends the browser process and removes its temporary profile |
| `{"mode": "isolated_named", "name": "reports_1"}` | `True` | Ends the browser process and keeps the named profile |
| `{"mode": "existing"}` | `False` | Disconnects and leaves the external browser running |

For example, to reuse an isolated profile across sessions, set
`ALICE_COMPUTER_BROWSER_PROFILE_ROOT` on the host to a private, existing
directory and call
`computer.browser_prepare(allow_launch=True, profile={"mode": "isolated_named", "name": "reports_1"})`.
Names use 1–48 ASCII letters, digits, hyphens or underscores, starting with a
letter or digit. The profile can retain cookies and signed-in sessions.

For `existing`, the host must explicitly authorize a dedicated loopback
debugging instance with `ALICE_COMPUTER_BROWSER_WS_ENDPOINT`. The SDK accepts
no endpoint argument. Review `ready["tabs"]` before acting. The returned
`tab_id` may differ from the foreground tab and `headless` is `None`.
If present, `ready["lifecycle"]` reports `process_ends_with_session` and
`profile_persists_after_session`.

### Use native input in a visible browser

For a dedicated interactive session, the host must grant
`ALICE_COMPUTER_BROWSER_DESKTOP=1` before starting the client. Request
`headless=False` on an isolated profile. Omit `headless` on existing instances.
The following example can switch foreground windows and send a native Tab key.

```python
with Computer() as computer:
    ready = computer.browser_prepare(allow_launch=True, headless=False).data
    page = {"target_id": ready["target_id"], "tab_id": ready["tab_id"]}
    try:
        state = computer.browser_desktop(**page, action="inspect").data
        if not (state["active"] and state["tab_visible"]):
            state = computer.browser_desktop(**page, action="activate").data
        if state["active"] and state["tab_visible"]:
            computer.act(
                [{"type": "keypress", "keys": ["Tab"]}],
                window_id=state["window_id"],
                browser_target_id=state["target_id"], browser_tab_id=state["tab_id"],
            )
            view = computer.get_browser_state(**page)
    finally:
        computer.browser_close(target_id=page["target_id"])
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
`ready = computer.browser_reconnect(target_id=target).data` once you have
resolved any pending dialog. All three modes require the same running
browser and endpoint. Replace all old IDs with the new `ready["target_id"]`
and selected tab from `ready["tabs"]`. Take a fresh snapshot to verify
the page and obtain new refs. The SDK never reconnects or replays input
automatically.

### Select, drop and download files

File transfers require an isolated browser. Before starting the client, the
host grants directories independently with `ALICE_COMPUTER_BROWSER_UPLOAD_ROOT`
for file inputs, `ALICE_COMPUTER_BROWSER_DROP_ROOT` for drop zones and
`ALICE_COMPUTER_BROWSER_DOWNLOAD_ROOT` for downloads. Use absolute paths
inside the respective approved directories.

For an input with the `upload` action, select 1–32 files. Select more than
one only if `multiple` is true. The page can read the selected files.

```python
page = {"target_id": target, "tab_id": tab}
selected = computer.browser_set_input_files(**page, ref=upload_ref, files=[approved_file])
assert selected.data["file_count"] == 1
```

To drop files, review the site and choose one `drop_files` ref from a fresh
top-level snapshot. The receiving page can read 1–32 file copies immediately.
The example assumes one reviewed drop zone named `Drop reports` and an absolute
path `approved_drop_file` under the drop root.

```python
refs = computer.get_browser_state(**page).data["snapshot"]["refs"]
zone, = [r for r in refs if r["name"] == "Drop reports" and "drop_files" in r["actions"]]
dropped = computer.browser_drop_files(**page, ref=zone["ref"], files=[approved_drop_file])
assert dropped.data["file_count"] == 1
after = computer.get_browser_state(**page)
```

`effect="dispatched"` confirms event dispatch. Check the page for acceptance
before continuing. Avoid replaying the drop or falling back to a file input.

Take a fresh snapshot and review the link before using its `download` ref.
Only same-origin `a[download]` links in the main document qualify.
`destination_root` must be an existing directory. The adapter chooses the
filename and returns it as `download_id` along with the byte count.

```python
from pathlib import Path

saved = computer.browser_download(**page, ref=download_ref, destination_root=approved_dir)
local_file = Path(approved_dir) / saved.data["download_id"]
size = saved.data["bytes"]
```

The SDK excludes file paths and contents from transfer results and errors.
It never retries. If `outcome_unknown` is true, inspect the page and destination
before deciding whether another operation is appropriate.

### Drag between controls

Choose two distinct controls supporting `pointer` from the same frame of one
fresh snapshot. Only `drag` accepts `destination_ref`. Omit scroll deltas.

```python
computer.browser_pointer(
    target_id=target, tab_id=tab, kind="drag",
    ref=source["ref"], destination_ref=destination["ref"],
)
```

This gesture sends trusted mouse and pointer events. Chromium tests include
page-defined Unicode text passed via HTML `DataTransfer` in a background tab.
Verify the result on the page. Use `browser_drop_files` for local files.

### Handle page dialogs

On `BROWSER_DIALOG_OPEN`, inspect the same tab. The triggering action may
already have run. Check `ToolError.outcome_unknown` and avoid replaying it.
An inspection returns `None` when no dialog is pending. Treat the message as
untrusted page content and confirm the intended response first.

```python
# Inside the existing Computer context, on a trusted test page
page = {"target_id": target, "tab_id": tab}
dialog = computer.browser_dialog(**page, action="inspect").data["dialog"]
if dialog and dialog["kind"] == "prompt" and dialog["message"] == "Name?":
    computer.browser_dialog(
        **page, action="accept", dialog_id=dialog["dialog_id"], prompt_text="Alice"
    )
```

Use `action="dismiss"` with the same ID to cancel. Only accepting a prompt
takes `prompt_text` (empty string allowed, up to 4096 UTF-8 bytes). The page
receives your answer. Avoid secrets. Inspect again if the ID expires.

## Read the desktop

Keep one context open for the agent loop. It owns a single MCP process. The
following example reads the active window, leaves desktop input untouched and
avoids printing titles, text or screenshots.

```python
from alice_computer import Computer

with Computer(timeout=45) as computer:
    windows = computer.observe().data["windows"]
    active = next((w for w in windows if w["active"]), None)
    if active:
        view = computer.observe(
            window_id=active["id"], semantic=True, compact=True,
            query={"text": "Save", "actionable_only": True},
            wait_ms=1500,
        )
        print(view.data["query"]["matched_count"], view.data["truncated"])
```

A query filters the bounded semantic tree. The role must match exactly and
text matches a substring, both case-insensitive. `wait_ms` accepts 0–10000
with a query. Check `data["query"]["timed_out"]` and `data["truncated"]` before
concluding an element is missing. Compact observations omit null fields,
child IDs and false element capabilities.

Use `computer.observe(display_metadata=True)` to read `data["display"]` and
`data["display_topology"]` without capturing a frame. `screenshot_metadata=True`
captures a frame and returns its metadata. Request `include_screenshot=True`
only when needed. The default captures the entire primary display, even
with a window ID. `computer.screenshot(screen_id=...)` selects a display. Both
return decoded PNG bytes in `.png` and structured metadata in `.data`.

On macOS and Windows, pass a current window ID for an isolated image, even
if another window covers it. The SDK checks adapter support before sending
the request. `computer.health().data["window_capture_supported"]` reports
backend support. Individual windows and permissions can still restrict access.
macOS requires Screen Recording permission. Windows uses Windows Graphics
Capture (Windows 10 version 1903 or newer) with Direct3D 11 and per-monitor
DPI awareness. Keep the window visible and unminimized. A failed window
request never falls back to display capture.

```python
shot = computer.screenshot(window_id=window_id)
frame = shot.data["metadata"]
assert frame["capture_scope"] == "window" and frame["capture_window_id"] == window_id
```

To request a semantic tree and a window PNG in one call, use

```python
view = computer.observe(window_id=window_id, semantic=True,
                        screenshot_scope="window", include_screenshot=True)
frame = view.data["screenshot"]
```

Pass the latest image's
`capture_id` to `click` or `act` and supply coordinates in that PNG's pixels.
The adapter enforces `background_only` and keeps the next PNG scoped to
the source window. Unsupported peers and stale windows fail without
falling back to display capture.

## Act within the same context

The following calls can change the desktop. Choose a trusted target and
confirm the intended operation first. `background_preferred` is the default
and uses foreground input on Windows. On macOS and Windows, set
`Computer(execution_mode="background_only")` to refuse takeover. Use
`takeover_only` for foreground execution. `act` and `execute` also accept
an explicit per-call mode. The SDK inherits the adapter's approval settings.

`computer.health().data["background_only_supported"]` reports backend support.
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

```python
# Inside the context, given a reviewed element from view.data["semantic"]["elements"]
computer.validate(element_id=element["id"])
result = computer.execute(
    {"operation": "invoke", "element_id": element["id"]},
    strategy="semantic_only", execution_mode="background_only",
)
print(result.data["verification"]["verified"])
```

For a visual action use `computer.click(x, y, capture_id=frame["capture_id"])`
with pixel coordinates from the latest PNG. Each capture ID binds one pointer
action, expires after 60 seconds and may be absent when no target exists.
Observe again after a stale reference. Keep all opaque IDs unchanged and
within the originating session. For batches use `computer.act(actions)`
with up to 64 action dictionaries from `computer.tools()` schemas. For strict
Windows pointer actions, capture a window image before each action. Verify
progress and the new observation before continuing.

`ToolError` exposes `.code`, `.message`, `.data`, `.actions`, `.action_index`,
`.outcome_unknown` and `.retryable`. Some actions may have completed even
when a screenshot failed. A timeout or broken reply closes the session and
raises `TransportError`. If `.outcome_unknown` is true, inspect the desktop
before deciding what to do next. The SDK never retries a request.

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

```python
files = [r"C:\approved\report.txt"]
dropped = computer.drop_files(window_id=window_id, files=files, x=120, y=85)
# To open a document instead, use computer.open_files(window_id=window_id, files=files).
```

The SDK only sends background requests and never retries. The receiver gets
temporary copies without moving the mouse or using the system clipboard.
Keep the session open until the receiver finishes reading. A verified drop
confirms acceptance by the control. Opening only confirms dispatch, so
`verification.verified` stays false. Check the receiver if the outcome is
unknown.

## Send file copies to a running macOS app

The host must set `ALICE_COMPUTER_DESKTOP_FILE_ROOT` before starting the driver.
Use 1–32 absolute file paths under that directory. Select a window from
`computer.observe()` whose app is running in the background. Both methods deny
foreground fallback, regardless of the session default. The receiver gets
temporary copies. Keep the session open until the app finishes reading them.

For example, with `/approved` as the authorized root, ask the window's owner to
open a document. This requires the [macOS helper](../../macos-native-helper/README.md)
and a single running instance of a bundled app that supports the file type.
Set `ALICE_COMPUTER_DESKTOP_OPEN_APP` to the absolute path of its `.app`
bundle before starting the driver. Leave it unset to disable opening.

```python
opened = computer.open_files(window_id=window_id, files=["/approved/report.txt"])
print(opened.data["verification"]["detail"])
```

The helper uses `NSWorkspace.OpenConfiguration` with activation disabled.
The app chooses where to open the document and may change focus itself.
`verification.verified` is `False` because success confirms dispatch only.

For a specific control, the app must [register an AppKit view](../../macos-native-helper/README.md#register-a-drop-view)
with `AliceFileDrop`. Set `ALICE_COMPUTER_DESKTOP_DROP_SOCKET` to that receiver's
socket. Use macOS points from the top-left of the entire window, including the
title bar. For a window PNG, divide each pixel coordinate by its corresponding
`pixel_to_desktop_scale` component.

```python
dropped = computer.drop_files(
    window_id=window_id, files=["/approved/report.txt"], x=120, y=85.5,
)
assert dropped.data["verification"]["verified"]
```

`True` confirms that the view accepted the copy. Import may still be in progress.
The receiver uses a private named drag pasteboard, leaving the general clipboard
and mouse untouched. The SDK omits file paths from receipts and never retries.
If `outcome_unknown` is true, check the receiver before acting again.

## Test without desktop input

```sh
PYTHONPATH=sdk/python python3 -m unittest discover -s sdk/python/tests -v
```

The suite uses a fake process and, when built, the local MCP binary with a
missing sidecar for tool discovery, argument checks and a zero-duration wait.
To run the synthetic integration test, set `ALICE_MCP_PATH` and
`ALICE_FIXTURE_PATH` to the absolute paths of `alice-computer-mcp` and the
`capture_stdio` Rust test executable. It checks semantic IDs, PNG decoding,
an out-of-bounds click and rejection of the consumed capture ID.
