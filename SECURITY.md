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

## Browser sessions

By default the broker launches a disposable Chromium profile. Only a trusted
host should configure the executable and optional browser environment variables.
Keep these grants out of request payloads, logs and shared configuration.

- `ALICE_COMPUTER_BROWSER_DESKTOP=1` permits explicit visible launches. A visible browser can take focus and show private content. Use a dedicated desktop. Native input can reach the browser chrome, so review the intended window, tab and focused field before dispatch. Pass both browser IDs and the native window ID to bind a batch. The guard verifies the selection before each input. It cannot make tab changes and OS input atomic or constrain the effects of a shortcut. Existing instances and headless sessions do not support this bridge.
- `ALICE_COMPUTER_BROWSER_PROFILE_ROOT` grants use of **all** named profiles under that private directory. Give each trust domain its own root. Named profiles can hold authenticated sessions after disconnect. Secure them like browser data and retire them when no longer needed.
- `ALICE_COMPUTER_BROWSER_WS_ENDPOINT` grants control of the specified running browser, including its open tabs and sites where it is signed in. Use a dedicated instance. Loopback alone does not authenticate a peer. The host must establish endpoint ownership and control local access. Disconnecting leaves the process, debugging listener and browser settings intact. The instance's own download preferences still apply to ordinary navigation and clicks.
- `ALICE_COMPUTER_BROWSER_FRAME_ORIGINS` grants access to the specified HTTP(S) origins embedded in pages of owned instances. Restrict the list to trusted origins. Review the embedding page, the content ref's origin and the resulting `frame_origin` before sending input. Subframe access does not grant file transfers. A scoped snapshot still captures the entire tab viewport when a PNG is requested.
- `ALICE_COMPUTER_BROWSER_UPLOAD_ROOT` allows a page to receive files from that tree via a selection. Selection alone can send their contents. Grant a minimal, trusted staging directory containing only approved files.
- `ALICE_COMPUTER_BROWSER_DOWNLOAD_ROOT` permits creation of files below that root. Use a private local filesystem supporting hard links. Browser download permissions briefly apply to the whole owned context. Keep other activity out of that browser. Only a matching frame, URL and completed transfer can publish a file. Size checks limit accepted files, not network traffic or all transient disk usage.

Keep profile, upload and download trees separate and protected against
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
