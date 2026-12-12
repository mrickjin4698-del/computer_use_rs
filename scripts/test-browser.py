"""Opt-in browser acceptance test using an isolated browser and a loopback fixture."""

import argparse
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import sys
import tempfile
import threading
import time
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(ROOT / "sdk/python"))
from alice_computer import Computer, ToolError  # noqa: E402


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


def rejected(code, operation, **kwargs):
    try:
        operation(**kwargs)
    except ToolError as error:
        if error.code != code or error.outcome_unknown:
            raise
    else:
        raise RuntimeError(f"{operation.__name__} should have returned {code}")


@contextmanager
def local_page():
    pages = {p.stem: p.read_bytes() for p in (ROOT / "scripts/browser-fixture").glob("*.html")}
    replace = threading.Event()
    replaced = threading.Event()

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def do_GET(self):
            path = self.path.partition("?")[0]
            if path == "/wait":
                self.send_response(204 if replace.wait(20) else 408)
            elif path == "/done":
                replaced.set()
                self.send_response(204)
            elif path == "/redirect-download":
                self.send_response(302)
                self.send_header("Location", "/payload")
            elif path == "/payload":
                payload = b"alice-local-download\n"
                self.send_response(200)
                self.send_header("Content-Type", "application/octet-stream")
                self.send_header("Content-Disposition", 'attachment; filename="../../attempted.txt"')
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)
                return
            elif path == "/child-redirect":
                self.send_response(302)
                self.send_header("Location", f"http://localhost:{self.server.server_port}/child")
            elif path in ("/", "/swap") or path[1:] in pages:
                html = pages["index" if path in ("/", "/swap") else path[1:]]
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Content-Length", str(len(html)))
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                self.wfile.write(html)
                return
            else:
                self.send_response(404)
            self.end_headers()

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", replace, replaced
        finally:
            replace.set()
            server.shutdown()
            thread.join()


def snapshot(client, page, expected=None, **options):
    # Only poll reads. Never replay a browser mutation on an ambiguous result.
    deadline = time.monotonic() + 5
    while True:
        view = client.get_browser_state(**page, **options)
        check(view.data["tab_id"] == page["tab_id"], "Snapshot came from a different tab")
        check(view.data["target_id"] == page["target_id"], "Browser target changed")
        data = view.data["snapshot"]
        if expected is None or expected in data["outline"]:
            return data
        check(time.monotonic() < deadline, f"Missing page response {expected!r}")
        time.sleep(0.05)


def control(data, name, action="click"):
    matches = [r for r in data["refs"] if r["name"] == name and action in r["actions"]]
    check(len(matches) == 1, f"Expected one {name!r} control supporting {action}")
    return matches[0]["ref"]


def dialog_action(operation, **kwargs):
    # The opening event may beat the command response. Both orders are valid.
    try:
        data = operation(**kwargs).data
    except ToolError as error:
        if error.code != "BROWSER_DIALOG_OPEN" or not error.outcome_unknown or error.retryable:
            raise
    else:
        check(data["effect"] == "dispatched", "Missing dispatch acknowledgement")


def pending_dialog(client, page, kind, message=None):
    deadline = time.monotonic() + 5
    while True:
        result = client.browser_dialog(**page, action="inspect").data
        check(all(result[k] == v for k, v in page.items()), "Wrong dialog scope")
        dialog = result["dialog"]
        if dialog is not None:
            check(set(dialog) == {"dialog_id", "kind", "message"}, "Unexpected dialog fields")
            check(dialog["kind"] == kind and (message is None or dialog["message"] == message),
                  "Incorrect dialog")
            check("default-canary" not in json.dumps(result), "Prompt default leaked")
            return dialog["dialog_id"]
        check(time.monotonic() < deadline, f"Missing {kind} dialog")
        time.sleep(0.05)


def exercise_dialogs(client, page, other, url):
    client.browser_navigate(**page, url=url + "/dialogs")
    data = snapshot(client, page, "Dialogs ready")
    check(client.browser_dialog(**page, action="inspect").data["dialog"] is None, "Phantom dialog")
    ask = control(data, "Ask")
    dialog_action(client.browser_click, **page, ref=ask)
    prompt = pending_dialog(client, page, "prompt", "Enter a label")
    rejected("BROWSER_DIALOG_OPEN", client.browser_reconnect, target_id=page["target_id"])
    rejected("BROWSER_DIALOG_OPEN", client.get_browser_state, **page)
    rejected("BROWSER_DIALOG_OPEN", client.browser_navigate, **page, url=url + "/")
    rejected("BROWSER_STALE_DIALOG", client.browser_dialog, **other, action="accept", dialog_id=prompt)
    check(client.browser_dialog(**other, action="inspect").data["dialog"] is None, "Cross-tab dialog")
    snapshot(client, other)
    check(pending_dialog(client, page, "prompt", "Enter a label") == prompt, "Dialog ID changed")
    answer = client.browser_dialog(**page, action="accept", dialog_id=prompt, prompt_text="你好 café")
    check(answer.data["effect"] == "dispatched" and "café" not in str(answer.data), "Prompt reply leaked")
    rejected("BROWSER_STALE_DIALOG", client.browser_dialog, **page, action="accept", dialog_id=prompt)
    rejected("BROWSER_REF_STALE", client.browser_click, **page, ref=ask)
    data = snapshot(client, page, "Prompt accepted 1")
    dialog_action(client.browser_click, **page, ref=control(data, "Chain"))
    confirm = pending_dialog(client, page, "confirm", "Continue?")
    rejected("INVALID_ARGUMENTS", client.browser_dialog, **page, action="accept",
             dialog_id=confirm, prompt_text="do not send")
    dialog_action(client.browser_dialog, **page, action="dismiss", dialog_id=confirm)
    alert = pending_dialog(client, page, "alert", "Decision recorded")
    check(alert != confirm, "Chained dialogs shared an ID")
    rejected("BROWSER_STALE_DIALOG", client.browser_dialog, **page, action="accept", dialog_id=confirm)
    client.browser_dialog(**page, action="accept", dialog_id=alert)
    data = snapshot(client, page, "Declined")
    dialog_action(client.browser_click, **page, ref=control(data, "Later"))
    timer = pending_dialog(client, page, "alert", "From timer")
    client.browser_dialog(**page, action="dismiss", dialog_id=timer)
    data = snapshot(client, page, "Timer resumed")
    client.browser_click(**page, ref=control(data, "Protect changes"))
    snapshot(client, page, "Navigation guarded")
    # Chromium chooses the text of a beforeunload confirmation.
    dialog_action(client.browser_tab, **page, action="close")
    closing = pending_dialog(client, page, "beforeunload")
    client.browser_dialog(**page, action="dismiss", dialog_id=closing)
    snapshot(client, page, "Navigation guarded")
    dialog_action(client.browser_navigate, **page, url=url + "/")
    leave = pending_dialog(client, page, "beforeunload")
    client.browser_dialog(**page, action="dismiss", dialog_id=leave)
    snapshot(client, page, "Navigation guarded")
    dialog_action(client.browser_navigate, **page, url=url + "/")
    leave_again = pending_dialog(client, page, "beforeunload")
    check(leave_again != leave, "Reopened dialog reused an ID")
    client.browser_dialog(**page, action="accept", dialog_id=leave_again)
    after = client.get_browser_state(**page, query="Fixture ready", wait_ms=3000)
    check(not after.data["wait"]["timed_out"], "Accepted navigation did not commit")


def nested_button(data):
    buttons = [r for r in data["refs"] if r["name"] == "Duplicate"]
    paths = {(r["frame_depth"], r["shadow_depth"]): r["ref"] for r in buttons}
    check(len(buttons) == 2 and set(paths) == {(0, 0), (2, 2)}, "Wrong nested button identity")
    return paths[2, 2]


def exercise_nested(client, page, url, replace, replaced):
    replace.clear()
    replaced.clear()
    client.browser_navigate(**page, url=url + "/nested")
    data = snapshot(client, page, "Nested ready", include_screenshot=True)
    coverage = data["coverage"]
    check(coverage["frames"] == 3 and coverage["shadow_roots"] == 2 and coverage["skipped_frames"] == 2,
          f"Unexpected traversal coverage {coverage}")
    for hidden in ("Closed canary", "Opaque canary", "Nested password", "nested-canary", "password-canary",
                   "Transformed canary", "Unassigned canary"):
        check(hidden not in json.dumps(data), "Nested content leaked")
    rejected("BROWSER_TARGET_COVERED", client.browser_click, **page, ref=control(data, "Behind glass"))
    data = snapshot(client, page, query="Shadow action")
    client.browser_pointer(**page, ref=control(data, "Shadow action", "pointer"), kind="hover")
    data = snapshot(client, page, "Trusted shadow hover")
    client.browser_click(**page, ref=control(data, "Slotted"))
    snapshot(client, page, "Trusted slot")
    data = snapshot(client, page, query="Nested input", wait_ms=1000)
    client.browser_type(**page, ref=control(data, "Nested input", "type"), text="嵌套 café", replace=True)
    data = snapshot(client, page, "Nested typed")
    client.browser_click(**page, ref=nested_button(data))
    data = snapshot(client, page, "Nested clicked")
    old_dest = control(data, "Drop zone", "pointer")
    rejected("BROWSER_ACTION_UNAVAILABLE", client.browser_pointer, **page, kind="drag",
             ref=control(data, "Drag handle", "pointer"), destination_ref=control(data, "Slotted"))
    data = snapshot(client, page)
    rejected("BROWSER_REF_STALE", client.browser_pointer, **page, kind="drag",
             ref=control(data, "Drag handle", "pointer"), destination_ref=old_dest)
    data = snapshot(client, page)
    client.browser_pointer(**page, kind="drag", ref=control(data, "Drag handle", "pointer"),
                           destination_ref=control(data, "Drop zone", "pointer"))
    data = snapshot(client, page, "Trusted drop 1")
    old = nested_button(data)
    replace.set()
    check(replaced.wait(5), "The page did not confirm frame reload")
    rejected("BROWSER_REF_STALE", client.browser_click, **page, ref=old)
    data = snapshot(client, page, "Frame reloaded")
    client.browser_click(**page, ref=nested_button(data))
    snapshot(client, page, "Nested clicked")


def exercise(client, url, replace, replaced):
    from browser_keys import exercise_keys
    from browser_events import exercise_events
    from browser_stability import exercise_stability
    from browser_segments import exercise_segments
    rejected("BROWSER_DESKTOP_DENIED", client.browser_prepare, allow_launch=True, headless=False)
    ready = client.browser_prepare(allow_launch=True).data
    check(ready["profile"] == "isolated_new" and ready["headless"], "Unexpected browser profile")
    target = ready["target_id"]
    page = {"target_id": target, "tab_id": ready["tab_id"]}
    rejected("BROWSER_DESKTOP_UNAVAILABLE", client.browser_desktop, **page, action="inspect")
    rejected("BROWSER_DESKTOP_UNAVAILABLE", client.act, actions=[{"type":"type","text":"fixture"}],
             window_id="unrelated", browser_target_id=target, browser_tab_id=page["tab_id"])
    client.browser_navigate(**page, url=url + "/?q=query-canary#fragment-canary")
    snapshot(client, page, "Fixture ready")
    immediate = client.get_browser_state(**page,query="Fixture ready",wait_ms=500)
    check(immediate.data["wait"] == {"timed_out": False, "attempts": 1}, "Immediate match missed")
    missing = client.get_browser_state(**page,query="No fixture match",wait_ms=150)
    check(missing.data["wait"]["timed_out"] and not missing.data["snapshot"]["refs"], "Missing query failed to time out")
    view = client.get_browser_state(**page, include_screenshot=True)
    check(view.png and view.png.startswith(b"\x89PNG\r\n\x1a\n") and len(view.png) > 100, "Missing tab PNG")
    check(view.capture_id is None, "Browser capture acquired a desktop capture ID")
    check(len(view.data["tabs"]) >= 1, "No browser tabs")
    serialized = json.dumps(view.data)
    for hidden in ("seeded-input-value", "password-canary", "code-canary", "query-canary", "fragment-canary"):
        check(hidden not in serialized, "Snapshot exposed a form value or private URL parameter")
    data = view.data["snapshot"]
    current_tab = next(r for r in view.data["tabs"] if r["tab_id"] == page["tab_id"])
    check(current_tab["url"] == url + "/" and current_tab["title"] == data["title"] == "Browser test",
          "Tab metadata did not identify the snapshotted document")
    check(not view.data["tabs_truncated"], "Unexpected tab truncation")
    forbidden = {"Private password", "Private file", "Private code", "Disabled control"}
    check(not any(r["name"] in forbidden for r in data["refs"]), "Unsafe control acquired a ref")
    rejected("BROWSER_TARGET_COVERED", client.browser_click, **page, ref=control(data, "Covered"))
    bounded = snapshot(client, page, max_elements=1)
    check(len(bounded["refs"]) == 1 and bounded["truncated"], "Element limit did not truncate")
    filtered = snapshot(client, page, query="aPpLy")
    check(len(filtered["refs"]) == 1, "Query returned unrelated controls")
    old = control(filtered, "Apply")
    snapshot(client, page)
    rejected("BROWSER_REF_STALE", client.browser_click, **page, ref=old)

    data = snapshot(client, page)
    client.browser_type(**page, ref=control(data, "Search", "type"), text="你好 café", replace=True)
    data = snapshot(client, page, "Typed correctly")
    submit = control(data, "Apply")
    client.browser_click(**page, ref=submit)
    rejected("BROWSER_REF_STALE", client.browser_click, **page, ref=submit)
    data = snapshot(client, page, "Applied 1")
    client.browser_pointer(**page, ref=control(data, "Hover here", "pointer"), kind="hover")
    data = snapshot(client, page, "Trusted hover")
    client.browser_pointer(**page, ref=control(data, "Scroll here", "pointer"), kind="scroll", delta_y=180)
    snapshot(client, page, "Trusted scroll")

    second = client.browser_tab(target_id=target, action="new").data["tab_id"]
    check(second != page["tab_id"], "New tab reused an existing ID")
    other = {"target_id": target, "tab_id": second}
    client.browser_navigate(**other, url=url + "/")
    data = snapshot(client, other, "Fixture ready")
    # Target.createTarget opened this tab in the background. Input stays
    # scoped to this tab without bringing it to the front.
    client.browser_type(**other, ref=control(data, "Search", "type"), text="你好 café", replace=True)
    data = snapshot(client, other, "Typed correctly")
    client.browser_pointer(**other, ref=control(data, "Gesture", "pointer"), kind="double_click")
    snapshot(client, other, "Trusted double")
    marker = client.get_browser_state(**other, query="Async marker", wait_ms=3000, include_screenshot=True)
    check(not marker.data["wait"]["timed_out"] and "Async marker" in marker.data["snapshot"]["outline"]
          and marker.png, "Delayed content was not captured")
    data = snapshot(client, other)
    client.browser_pointer(**other, ref=control(data, "Gesture", "pointer"), kind="right_click")
    snapshot(client, other, "Trusted context")
    snapshot(client, page, "Trusted scroll")
    state = client.get_browser_state(target_id=target).data
    check("snapshot" not in state and {r["tab_id"] for r in state["tabs"]} >= {page["tab_id"], second},
          "Browser tab list omitted a tab or returned an unsolicited snapshot")
    old = control(snapshot(client, page), "Apply")
    rejected("BROWSER_REF_STALE", client.browser_click, **other, ref=old)
    client.browser_navigate(**other, url=url + "/drag")
    data = snapshot(client, other, "Drag ready")
    check(not any("drop_files" in r["actions"] for r in data["refs"]), "File drop available without grant")
    client.browser_pointer(**other, kind="drag", ref=control(data, "Task card", "pointer"),
                           destination_ref=control(data, "Done lane", "pointer"))
    snapshot(client, other, "Trusted HTML drop")
    snapshot(client, page, "Trusted scroll")
    print("PASS: trusted HTML drag with Unicode DataTransfer in a background tab")
    exercise_dialogs(client, page, other, url)
    client.browser_tab(**other, action="close")
    rejected("BROWSER_TAB_STALE", client.get_browser_state, **other)

    client.browser_navigate(**page, url=url + "/swap")
    rejected("BROWSER_REF_STALE", client.browser_click, **page, ref=old)
    data = snapshot(client, page, "Fixture ready")
    same_label = control(data, "Replaceable")
    replace.set()
    check(replaced.wait(5), "The page did not confirm replacement")
    rejected("BROWSER_REF_STALE", client.browser_click, **page, ref=same_label)
    control(snapshot(client, page, "Replaced"), "Replaceable")
    exercise_nested(client, page, url, replace, replaced)
    exercise_segments(client, page, url, snapshot, control, rejected, check)
    exercise_keys(client, page, url, snapshot, control, rejected, check)
    exercise_stability(client, page, url, snapshot, control, rejected, check)
    exercise_events(client, page, url, snapshot, control, rejected, check)
    # Explicit session cleanup is still possible while a renderer is paused.
    client.browser_navigate(**page, url=url + "/dialogs")
    data = snapshot(client, page, "Dialogs ready")
    dialog_action(client.browser_click, **page, ref=control(data, "Ask"))
    pending = pending_dialog(client, page, "prompt", "Enter a label")
    check(client.browser_close(target_id=target).data["closed"], "Browser close was not confirmed")
    rejected("BROWSER_TARGET_STALE", client.get_browser_state, target_id=target)
    fresh = client.browser_prepare(allow_launch=True).data
    check(fresh["target_id"] != target, "Browser restart reused an old target")
    rejected("BROWSER_STALE_DIALOG", client.browser_dialog, target_id=fresh["target_id"],
             tab_id=fresh["tab_id"], action="accept", dialog_id=pending)
    rejected("BROWSER_TARGET_STALE", client.get_browser_state, target_id=target)
    rejected("BROWSER_TAB_STALE", client.get_browser_state, target_id=fresh["target_id"], tab_id=page["tab_id"])
    # Deliberately leave this last instance for the MCP EOF shutdown path.
    print("PASS: isolated browser, tab PNG, filtered wait, redaction, Unicode input on two tabs, "
          "click, hover, wheel, double/right click, prompt, chained, async and beforeunload dialogs, "
          "nested shadow/frame controls, slots, trusted drag, DOM replacement, stale refs and cleanup")


def binding(ready):
    return {key: ready[key] for key in ("target_id", "tab_id")}


def no_transfer_refs(client, page, url):
    client.browser_navigate(**page, url=url + "/transfers")
    data = snapshot(client, page, "Transfers ready")
    check(not any({"upload", "download", "drop_files"}.intersection(r["actions"]) for r in data["refs"]),
          "Transfer actions available outside an authorized session")


def exercise_sessions(binary, url):
    from browser_transfers import exercise_transfers

    def connect():
        return Computer(binary, ROOT / "target/unused-desktop-sidecar")

    named = {"mode": "isolated_named", "name": "Test-Profile_1"}
    existing = {"mode": "existing"}
    with connect() as client:
        rejected("BROWSER_ATTACH_DENIED", client.browser_prepare, allow_launch=False, profile=existing)
        rejected("BROWSER_PROFILE_DENIED", client.browser_prepare, allow_launch=True, profile=named)
        page = binding(client.browser_prepare(allow_launch=True).data)
        no_transfer_refs(client, page, url)

    with tempfile.TemporaryDirectory() as tmp:
        profiles, uploads, downloads, drops = (Path(tmp) / name for name in ("profiles", "uploads", "downloads", "drops"))
        for directory in (profiles, uploads, downloads, drops):
            directory.mkdir(mode=0o700)
        env = {"ALICE_COMPUTER_BROWSER_PROFILE_ROOT": str(profiles),
               "ALICE_COMPUTER_BROWSER_UPLOAD_ROOT": str(uploads),
               "ALICE_COMPUTER_BROWSER_DROP_ROOT": str(drops),
               "ALICE_COMPUTER_BROWSER_DOWNLOAD_ROOT": str(downloads)}
        with patch.dict(os.environ, env), connect() as owner:
            ready = owner.browser_prepare(allow_launch=True, profile=named).data
            check(ready["lifecycle"] == {"process_ends_with_session": True, "profile_persists_after_session": True},
                  "Wrong named profile lifecycle")
            page = binding(ready)
            owner.browser_navigate(**page, url=url + "/storage")
            snapshot(owner, page, "Clean storage")
            # Grant only the endpoint of the test instance we just launched.
            port_file, = profiles.glob("*/DevToolsActivePort")
            port, path = port_file.read_text().splitlines()
            endpoint = f"ws://127.0.0.1:{port}{path}"
            with patch.dict(os.environ, {"ALICE_COMPUTER_BROWSER_WS_ENDPOINT": endpoint}), connect() as peer:
                rejected("BROWSER_PROFILE_BUSY", peer.browser_prepare, allow_launch=True, profile=named)
                attached = peer.browser_prepare(allow_launch=False, profile=existing).data
                check(not attached["lifecycle"]["process_ends_with_session"] and attached["headless"] is None,
                      "Unexpected instance ownership")
                check(path not in str(attached) and str(profiles) not in str(attached), "Endpoint or path leaked")
                peer_page = binding(attached)
                rejected("BROWSER_DESKTOP_UNAVAILABLE", peer.browser_desktop, **peer_page, action="activate")
                rejected("BROWSER_EVENTS_DENIED", peer.browser_events, target_id=attached["target_id"], action="start")
                check(peer_page["target_id"] != page["target_id"], "Connections shared a binding")
                rejected("BROWSER_TARGET_STALE", peer.get_browser_state, **page)
                data = snapshot(peer, peer_page, "Clean storage")
                peer.browser_click(**peer_page, ref=control(data, "Remember fixture"))
                snapshot(owner, page, "State saved")
                no_transfer_refs(peer, peer_page, url)
                peer.browser_close(target_id=peer_page["target_id"])
                snapshot(owner, page, "Transfers ready")
                reattached = peer.browser_prepare(allow_launch=False, profile=existing).data
                rejected("BROWSER_TARGET_STALE", peer.get_browser_state, **peer_page)
                snapshot(peer, binding(reattached), "Transfers ready")
                # A second detach via EOF must leave the owner's instance alive.
            snapshot(owner, page, "Transfers ready")
            owner.browser_close(target_id=page["target_id"])

        with patch.dict(os.environ, env), connect() as restarted:
            other = restarted.browser_prepare(allow_launch=True, profile={**named, "name": "Other"}).data
            restarted.browser_navigate(**binding(other), url=url + "/storage")
            snapshot(restarted, binding(other), "Clean storage")
            restarted.browser_close(target_id=other["target_id"])
            restored = binding(restarted.browser_prepare(allow_launch=True, profile=named).data)
            rejected("BROWSER_TARGET_STALE", restarted.get_browser_state, **page)
            restarted.browser_navigate(**restored, url=url + "/storage")
            snapshot(restarted, restored, "State persisted")
            print("PASS: host-only attach, detach and EOF, named profile lock, isolation and site data persistence")
            transfer_tab = restarted.browser_tab(target_id=restored["target_id"], action="new").data["tab_id"]
            background = {**restored, "tab_id": transfer_tab}
            exercise_transfers(restarted, background, url, uploads, downloads, drops, snapshot, control, rejected, check)
            snapshot(restarted, restored, "State persisted")


def exercise_frames(binary):
    with local_page() as (url, reload_frame, reloaded), local_page() as (remote, _, _):
        other_site = remote.replace("127.0.0.1", "localhost")

        def load(client, page, origin, suffix=""):
            client.browser_navigate(**page, url=url + "/frames?origin=" + origin + suffix)
            parent = snapshot(client, page, "Child loaded")
            check("Child ready" not in parent["outline"], "Frame content escaped its scope")
            return [r for r in parent["content_refs"] if r["role"] == "iframe"]

        def scope(client, page, origin):
            parent = snapshot(client, page)
            frames = [r for r in parent["content_refs"] if r["role"] == "iframe"]
            check(len(frames) == 1 and frames[0]["origin"] == origin, "Frame owner or origin mismatch")
            return frames[0]["ref"]

        def inside(client, page, origin, **options):
            data = snapshot(client, page, scope_ref=scope(client, page, origin), **options)
            check(data["frame_origin"] == origin, "Missing committed frame origin")
            check("frame-canary" not in str(data) and "child-hidden-seed" not in str(data), "Frame value leak")
            check(all(r["frame_depth"] == 1 and not {"upload", "download"}.intersection(r["actions"])
                      for r in data["refs"]), "Invalid frame actions or depth")
            return data

        unused = ROOT / "target/no-sidecar"
        with Computer(binary, unused) as client:
            page = binding(client.browser_prepare(allow_launch=True).data)
            check(not load(client, page, remote), "Cross-origin frame opt-in ignored")
        with patch.dict(os.environ, {"ALICE_COMPUTER_BROWSER_FRAME_ORIGINS": remote + "," + other_site}), \
                Computer(binary, unused) as client:
            page = binding(client.browser_prepare(allow_launch=True).data)
            check(not load(client, page, remote, "&opaque"), "Sandboxed frame received a scope")
            for origin in (remote, other_site):
                load(client, page, origin)
                data = inside(client, page, origin, include_screenshot=True)
                check("Child ready" in data["outline"] and "Child password" not in data["outline"],
                      "Expected a redacted child-only snapshot")
                ref = control(data, "Child field", "type")
                client.browser_type(**page, ref=ref, text="Child-42", mode="keystrokes", replace=True)
                data = inside(client, page, origin)
                check("Child typed" in data["outline"], "Keys were not routed to the child")
                client.browser_press_key(**page, ref=control(data, "Child field", "press_key"), key="Enter")
                data = inside(client, page, origin)
                check("Child Enter" in data["outline"], "Special key missed the child")
                client.browser_type(**page, ref=control(data, "Child field", "type"), text="嵌入", replace=True)
                data = inside(client, page, origin)
                check("Child unicode" in data["outline"], "Child field did not receive Unicode")
                client.browser_click(**page, ref=control(data, "Apply child"))
                data = inside(client, page, origin)
                check("Clicked inside" in data["outline"], "Child pointer coordinates were wrong")
                section, = [r for r in data["content_refs"] if r["name"] == "Inner section"]
                first = snapshot(client, page, scope_ref=section["ref"], max_elements=1)
                second = snapshot(client, page, continuation=first["continuation"])
                control(second, "Apply child")
                check(second["frame_origin"] == origin, "Pagination escaped the frame")
                load(client, page, origin, "&blocked")
                data = inside(client, page, origin)
                rejected("BROWSER_TARGET_COVERED", client.browser_click, **page, ref=control(data, "Apply child"))
                print("PASS: scoped cross-origin keyboard, pointer, pagination and parent overlay", origin)
            load(client, page, remote, "&redirect")
            rejected("BROWSER_FRAME_DENIED", client.get_browser_state, **page, scope_ref=scope(client, page, remote))
            load(client, page, other_site, "&reload")
            data = inside(client, page, other_site)
            reload_frame.set()
            check(reloaded.wait(5), "Child failed to reload")
            rejected("BROWSER_REF_STALE", client.browser_click, **page, ref=control(data, "Apply child"))
            # A reconnect of an owned browser must preserve the live tab and
            # rotate IDs even when the original tab is no longer blank.
            client.browser_events(target_id=page["target_id"], action="start", network=True)
            fresh = binding(client.browser_reconnect(target_id=page["target_id"]).data)
            rejected("BROWSER_EVENTS_INACTIVE", client.browser_events, target_id=fresh["target_id"], action="read")
            rejected("BROWSER_TARGET_STALE", client.get_browser_state, **page)
            snapshot(client, fresh, "Child loaded")
            check("Child ready" in inside(client, fresh, other_site)["outline"], "Frame lost on reconnect")
            print("PASS: default frame isolation, redirect denial, stale child and owned reconnect")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    binary = "alice-computer-mcp.exe" if os.name == "nt" else "alice-computer-mcp"
    parser.add_argument("--mcp", type=Path, default=ROOT / "target/release" / binary)
    parser.add_argument("--desktop", action="store_true",
                        help="Run only the interactive isolated browser and native window test")
    args = parser.parse_args()
    # An absent desktop sidecar catches accidental dependence on desktop input.
    with patch.dict(os.environ), local_page() as fixture:
        # Never consult the caller's profile grants or endpoint in acceptance tests.
        for suffix in ("WS_ENDPOINT", "PROFILE_ROOT", "UPLOAD_ROOT", "DOWNLOAD_ROOT", "DROP_ROOT", "FRAME_ORIGINS", "DESKTOP"):
            os.environ.pop("ALICE_COMPUTER_BROWSER_" + suffix, None)
        if args.desktop:
            from browser_desktop import exercise_desktop
            os.environ["ALICE_COMPUTER_BROWSER_DESKTOP"] = "1"
            with Computer(args.mcp.resolve()) as client:
                exercise_desktop(client, fixture[0], snapshot, control, rejected, check)
            return
        with Computer(args.mcp.resolve(), ROOT / "target/unused-desktop-sidecar") as client:
            exercise(client, *fixture)
        exercise_sessions(args.mcp.resolve(), fixture[0])
        from browser_reconnect import exercise_reconnect
        exercise_reconnect(args.mcp.resolve(), fixture[0], check, snapshot, control, rejected)
        exercise_frames(args.mcp.resolve())


if __name__ == "__main__":
    main()
