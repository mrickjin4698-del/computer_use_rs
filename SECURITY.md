# Security policy

## Reporting a vulnerability

Please report vulnerabilities privately to the repository maintainers before
opening a public issue. Include affected versions, reproduction steps, expected
impact, and any suggested mitigation. Do not include real credentials, private
screenshots, or personal desktop data.

## Integration requirements

- Run the sidecar with the same or lower integrity level as its host.
- Keep its stdio/RPC channel private to the spawning host process.
- Place `alice-computer-use-broker` in front of every model-originated action.
- Require explicit approval for destructive, security-sensitive, or ambiguous actions.
- Never log screenshot bytes, text from password controls, access tokens, or raw
  Windows security structures.
- Invalidate leases and observations after user interference, display changes,
  foreground-window changes, or process restarts.
- Treat an unverified action as uncertain: observe again instead of repeating it.

## macOS and Windows background operations

Window images can expose content hidden behind other applications. Limit
access to trusted clients and use `computer_screenshot` with `window_id` or
`computer_observe` with `screenshot_scope="window"` and `window_id`. The
default observation image covers the entire primary display. A window
image only scopes pixels. Window listings, accessibility text and titles
may still contain sensitive data. Never retry a failed window capture by
requesting a display image automatically.

Use `background_only` to prevent driver takeover. Window image references
enforce that mode, including when another window covers the target.
Apps can still open menus or change focus. Concurrent hardware input is
allowed only for eligible strict background actions when all relevant events
are attributed to a different, stable foreground process. The monitor tracks
counters and the last hardware destination PID without retaining typed text
or cursor coordinates. If an action may have run, verify the outcome before
issuing further input.

Windows requires explicit `background_only` for strict semantic operations.
The default may use global input. Window image references enforce strict
delivery for pointer actions. UI Automation providers execute application code
and may show dialogs or activate a window. Windows event attribution uses
foreground, capture and hit-test information at hook time. It cannot prove
which application eventually handled each event.

### Windows desktop files

Both operations require a private `ALICE_COMPUTER_DESKTOP_FILE_ROOT` and a
local `ALICE_COMPUTER_DESKTOP_DROP_PIPE` registered by the target application.
Opening additionally requires `ALICE_COMPUTER_DESKTOP_OPEN_APP` to point to its
trusted executable. Restrict the staging directory and binaries with Windows
ACLs. The sidecar checks the server PID, and the receiver checks the client
executable path. A pipe name is not a secret. These checks cannot isolate
hostile code running as the same user. Drop the receiver to revoke access.
An accepted copy can be read or forwarded immediately. Do not automatically
repeat a request that lost its acknowledgement. See the
[Windows receiver contract](docs/windows-background.md).

### macOS desktop files

`ALICE_COMPUTER_DESKTOP_FILE_ROOT` grants access to all eligible files in that
tree. Use a dedicated private directory separate from browser grants. Keep
the host configuration, receiver and executables under trusted control.
The recipient can immediately read, import or transmit the copies. Leave the
session open while it reads them. After an abrupt exit check for leftover
temporary copies. Never replay a delivery after interruption or lost confirmation.

- `open_files` also requires `ALICE_COMPUTER_DESKTOP_OPEN_APP` to name the
  absolute path to a trusted `.app`. Leave it unset when focus changes would be
  disruptive. The helper asks Launch Services to open copies without activation.
  It checks for one running instance, but the app can exit between the check
  and dispatch. The system could relaunch it, or the app could activate itself.
  A changed recipient or foreground after dispatch leaves the outcome unknown.
  A successful dispatch alone does not confirm import.
- `drop_files` requires a registered AppKit view and a host-configured
  `ALICE_COMPUTER_DESKTOP_DROP_SOCKET` in a private directory. Both endpoints
  check the peer's user ID. The sidecar checks the receiver PID, and the
  receiver checks the sidecar executable path. This does not isolate a hostile
  process running as the same user. Protect the executable and socket directory
  against replacement. Revoke the receiver with `stop()` when finished.
  A separate named pasteboard carries the file URLs during callbacks. Treat
  them as sensitive even though the general clipboard is untouched.

## Browser sessions

By default the broker launches a disposable Chromium profile. Only a trusted
host should configure the executable and optional browser environment variables.
Keep these grants out of request payloads, logs and shared configuration.

- `ALICE_COMPUTER_BROWSER_DESKTOP=1` permits explicit visible launches. A visible browser can take focus and show private content. Use a dedicated desktop. Native input can reach the browser chrome, so review the intended window, tab and focused field before dispatch. Pass both browser IDs and the native window ID to bind a batch. The guard verifies the selection before each input. It cannot make tab changes and OS input atomic or constrain the effects of a shortcut. Existing instances and headless sessions do not support this bridge.
- `ALICE_COMPUTER_BROWSER_PROFILE_ROOT` grants use of **all** named profiles under that private directory. Give each trust domain its own root. Named profiles can hold authenticated sessions after disconnect. Secure them like browser data and retire them when no longer needed.
- `ALICE_COMPUTER_BROWSER_WS_ENDPOINT` grants control of the specified running browser, including its open tabs and sites where it is signed in. Use a dedicated instance. Loopback alone does not authenticate a peer. The host must establish endpoint ownership and control local access. Disconnecting leaves the process, debugging listener and browser settings intact. The instance's own download preferences still apply to ordinary navigation and clicks.
- `ALICE_COMPUTER_BROWSER_FRAME_ORIGINS` grants access to the specified HTTP(S) origins embedded in pages of owned instances. Restrict the list to trusted origins. Review the embedding page, the content ref's origin and the resulting `frame_origin` before sending input. Subframe access does not grant file transfers. A scoped snapshot still captures the entire tab viewport when a PNG is requested.
- `ALICE_COMPUTER_BROWSER_UPLOAD_ROOT` allows a page to receive files from that tree via a selection. Selection alone can send their contents. Grant a minimal, trusted staging directory containing only approved files.
- `ALICE_COMPUTER_BROWSER_DROP_ROOT` independently allows a page to receive copies by drag and drop. Review the entire destination page, including its scripts. Other listeners can handle drag events, and a page may send files immediately. A failed or interrupted drop can have side effects. Inspect the page before taking further action.
- `ALICE_COMPUTER_BROWSER_DOWNLOAD_ROOT` permits creation of files below that root. Use a private local filesystem supporting hard links. Browser download permissions briefly apply to the whole owned context. Keep other activity out of that browser. Only a matching frame, URL and completed transfer can publish a file. Size checks limit accepted files, not network traffic or all transient disk usage.

Keep profile, upload, drop and download trees separate and protected against
concurrent changes by other users or processes. On Windows the host is
responsible for private ACLs. After a forced shutdown check for leftover
processes, profiles and temporary copies of files.

The browser uses the host's network access. Apply destination policy at the
host or network boundary, including redirects and subresources. Treat all
page text and images as untrusted input. Review actions with external effects.
Form values are excluded from the semantic outline, but a page can repeat
them in ordinary text, and a screenshot can include anything in the viewport.
Same-origin subframes and open shadow roots contribute to the outline.
Cross-origin frames can still appear in images. Treat dialog messages as
untrusted page content and review each decision. The driver omits the prompt
default and answer from dialog results, but the page receives an accepted
answer. Do not enter credentials or other secrets into prompts.
Do not use real credentials in synthetic tests.

Subscriptions are isolated to the current managed binding. HTTP(S) metadata
is opt-in. Origins, timing, sizes and status codes can still reveal activity.
Use a single-tab subscription where possible. CDP can deliver sensitive raw
events to the local process. The journal retains only allowlisted metadata
for up to 512 events. Keep protocol dumps disabled and stop listening when
finished. Coverage is best-effort during tab creation, detachment and overflow.
Do not treat an empty stream as evidence that no traffic occurred.

If a browser reply is lost, an action can already have taken effect. Reconnect
explicitly to the original endpoint and check the new tab list and page state.
Do not replay the input or reuse any previous references. If the driver cannot
confirm that the temporary download grant was revoked, it ends the owned
instance and refuses recovery.

## Scope

Security issues include policy bypasses, stale-reference acceptance, protected
surface access, password disclosure, unbounded evidence retention, process-channel
spoofing, and input injection outside the approved target.
