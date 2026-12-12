"""Subprocess fixture. Echo arguments and simulate selected MCP failures."""

import json
from pathlib import Path
import sys
import time

browser = {"target_id": "B", "tab_id": "T", "profile": "isolated_new", "headless": True}
listener = {}


def handle(request):
    method = request["method"]
    if method == "initialize":
        reply = {"protocolVersion": request["params"]["protocolVersion"]}
        if sys.argv[1] != "legacy":
            reply["capabilities"] = {"experimental": {"alice/windowCapture": {}}}
        return reply
    params = request["params"]
    args = params["arguments"]
    name = params["name"]
    data = {"args": args, "name": name, "request": request["id"]}
    content = []
    failed = False
    if name == "computer_execute" and args["intent"]["operation"] in ("open_files", "drop_files"):
        intent = args["intent"]
        operation = intent["operation"]
        drop = operation == "drop_files"
        assert args == {"execution_mode": "background_only", "strategy": "pixel_only",
                        "fallback_policy": "deny", "intent": intent}
        assert 1 <= len(intent["files"]) <= 32 and all(Path(f).is_absolute() for f in intent["files"])
        assert intent == {"operation": operation, "target_window_id": "desk", "files": intent["files"],
                          **({"x": 0, "y": 17.5} if drop else {})}
        scenario = sys.argv[1]
        backend = "win-native" if scenario.startswith("desktop_win") else "mac-native"
        detail = f"backend={backend}; route=background_{operation}"
        if scenario == "desktop_win_wrong_operation":
            detail = "backend=win-native; route=background_open_files"
        if scenario == "desktop_win_suffix":
            detail += " private bytes"
        data.update(final_outcome="performed", fallback_used=scenario == "desktop_fallback", verification={
            "verified": not drop if scenario == "desktop_unverified" else drop,
            "detail": "backend=private; route=background_drop_files" if scenario == "desktop_bad_route" else detail,
        })
        if scenario == "desktop_file_error":
            failed = True
            data["error"] = {"code": "ACTION_FAILED", "message": "private bytes " + intent["files"][0],
                             "retryable": True, "outcome_unknown": True}
            data["final_outcome"] = "outcome_unknown"
    if name == "computer_observe":
        data["semantic"] = {"elements": [{"id": "AX/测试:01"}]}
        data["query"] = {"matched_count": 1, "scanned_count": 2, "timed_out": False, "attempts": 1}
    if name == "computer_screenshot" or args.get("include_screenshot"):
        if name != "get_browser_state":
            key = "metadata" if name == "computer_screenshot" else "screenshot"
            data[key] = {"capture_id": "id:opaque/001"}
        content = [{"type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo="}]
    if name in ("browser_prepare", "browser_reconnect", "get_browser_state"):
        if name == "browser_prepare":
            browser["profile"] = args.get("profile", {}).get("mode", "isolated_new")
            browser["headless"] = None if browser["profile"] == "existing" else args.get("headless", True)
        elif args["target_id"] != browser["target_id"]:
            return {"isError": True, "content": [], "structuredContent": {"error": {"code": "BROWSER_TARGET_STALE"}}}
        if name == "browser_reconnect":
            assert set(args) == {"target_id"}
            if sys.argv[1] != "same_target":
                browser["target_id"] += ":new"
            if sys.argv[1] != "same_tab":
                browser["tab_id"] += ":new"
            if sys.argv[1] == "changed_profile":
                browser["profile"] = "existing"
            if sys.argv[1] == "changed_headless":
                browser["headless"] = not browser["headless"]
        data.update(target_id=browser["target_id"], tabs_truncated=False,
                    tabs=[{"tab_id": browser["tab_id"], "title": "", "url": "about:blank"}])
        if name != "get_browser_state":
            mode = browser["profile"]
            data.update(profile=mode, headless=browser["headless"], tab_id=browser["tab_id"])
            if "profile" in args or name == "browser_reconnect":
                data["lifecycle"] = {
                    "process_ends_with_session": mode != "existing",
                    "profile_persists_after_session": mode != "isolated_new",
                }
            if sys.argv[1] == "wrong_profile":
                data["profile"] = "isolated_new"
            if sys.argv[1] == "wrong_headless":
                data.pop("headless")
            if sys.argv[1] == "wrong_lifecycle":
                data["lifecycle"]["process_ends_with_session"] = True
        elif "tab_id" in args:
            data.update(tab_id=args["tab_id"], snapshot={
                "outline": "Search", "truncated": False,
                "content_refs": [{"ref": "scope:1", "role": "iframe", "name": "Results", "frame_depth": 0,
                                  "shadow_depth": 0, "origin": "https://frame.example"}],
                "continuation": None,
                "coverage": {"frames": 2, "shadow_roots": 1, "skipped_frames": 1},
                "refs": [{"ref": "p1:7", "role": "textbox", "name": "Search", "actions": ["type"],
                          "frame_depth": 1, "shadow_depth": 1}],
            })
            if sys.argv[1] == "drop":
                data["snapshot"]["refs"].append({"ref": "p1:8", "role": "generic", "name": "Drop reports",
                                                 "actions": ["drop_files"], "frame_depth": 0, "shadow_depth": 0})
            if "scope_ref" in args or "continuation" in args:
                data["snapshot"].update(frame_origin="https://frame.example", content_refs=[])
            if "scope_ref" in args:
                data["snapshot"].update(continuation="opaque:2", truncated=True)
            if "wait_ms" in args:
                missing = args["query"] == "Missing"
                data["wait"] = {"timed_out": missing, "attempts": 2 if args["wait_ms"] else 1}
                if missing:
                    data["snapshot"].update(outline="", refs=[])
    elif name == "browser_desktop":
        assert set(args) == {"target_id", "tab_id", "action"}
        active = args["action"] == "activate"
        data.update(target_id=args["target_id"], tab_id=args["tab_id"], active=active, tab_visible=active,
                    window_id="W", window={"id": "W", "active": active, "title": "", "bounds": {},
                                            "process_id": 123, "screen_id": None})
        if sys.argv[1] == "wrong_window":
            data["window"]["id"] = "other"
        if sys.argv[1] == "wrong_tab":
            data["tab_id"] = "other"
    elif name == "browser_events":
        scenario = sys.argv[1]
        action = args["action"]
        assert "execution_mode" not in args
        data.update(target_id=args["target_id"], active=action != "stop")
        if action == "start":
            listener.update(tab_id=args.get("tab_id"), network=args.get("network", False), next_after=0)
            data.update(listener)
            if scenario == "wrong_network":
                data["network"] = not listener["network"]
        elif not listener:
            failed = True
            data["error"] = {"code": "BROWSER_EVENTS_INACTIVE"}
        elif action == "stop":
            listener.clear()
        else:
            data.update(listener)
            tab = listener["tab_id"] or "T"
            events = [{"seq": 1, "kind": "tab_changed", "tab_id": tab, "origin": "https://example.org"}]
            if listener["network"]:
                events.append({"seq": 2, "kind": "request", "tab_id": tab, "origin": "https://example.org",
                               "request_id": "r1", "method": "GET", "resource_type": "Document",
                               "headers": "sensitive", "body": "sensitive"})
                events.append({"seq": 3, "kind": "response", "tab_id": tab, "request_id": "r1", "status": 200,
                               "from_disk_cache": 0 if scenario == "bad_cache" else False})
                events.append({"seq": 4, "kind": "finished", "tab_id": tab, "request_id": "r1",
                               "duration_ms": -1 if scenario == "bad_duration" else 18,
                               "encoded_bytes": 2**53 if scenario == "bad_size" else 0})
            after = args.get("after", 0)
            available = [event for event in events if event["seq"] > after]
            page = available[:args.get("limit", 64)]
            data.update(events=page, next_after=page[-1]["seq"] if page else after, dropped=0,
                        has_more=len(available) > len(page), timed_out=not page and bool(args.get("wait_ms")),
                        tabs_truncated=False, network_partial=False)
            if scenario == "bad_cursor":
                data["next_after"] += 1
            if scenario == "wrong_tab":
                page[0]["tab_id"] = "other"
            if scenario == "bad_origin":
                page[0]["origin"] += "/sensitive"
    elif name in ("browser_download", "browser_set_input_files", "browser_drop_files"):
        scenario = sys.argv[1]
        if scenario == "drop":
            assert name == "browser_drop_files" and args["ref"] == "p1:8"
        data.update(target_id="other" if scenario == "wrong_target" else args["target_id"],
                    tab_id="other" if scenario == "wrong_tab" else args["tab_id"],
                    effect="dispatched", contents="private bytes")
        if name == "browser_download":
            assert set(args) == {"target_id", "tab_id", "ref", "destination_root"}
            assert Path(args["destination_root"]).is_absolute()
            data.update(download_id="../bad" if scenario == "wrong_id_path" else "doc_1.txt",
                        bytes=-1 if scenario == "wrong_bytes" else 0)
        else:
            assert set(args) == {"target_id", "tab_id", "ref", "files"}
            assert 1 <= len(args["files"]) <= 32 and all(Path(path).is_absolute() for path in args["files"])
            data.update(file_count=0 if scenario == "wrong_count" else len(args["files"]))
        if scenario == "file_error":
            failed = True
            data["error"] = {"code": "BROWSER_FILE_FAILED", "message": str(args),
                             "outcome_unknown": True, "retryable": True}
        if scenario == "file_unknown":
            data["final_outcome"] = "outcome_unknown"
    elif name == "browser_dialog":
        scenario = sys.argv[1]
        data = {"target_id": args["target_id"], "tab_id": args["tab_id"]}
        assert "execution_mode" not in args
        if args["action"] == "inspect":
            assert set(args) == {"action", "target_id", "tab_id"}
            if scenario != "missing":
                data["dialog"] = None if scenario == "none" else {
                    "kind": "prompt", "dialog_id": "D", "message": "Name?",
                }
        elif args["dialog_id"] != "D":
            failed = True
            data["error"] = {"code": "BROWSER_DIALOG_STALE", "outcome_unknown": False}
        elif scenario == "dialog_unknown":
            failed = True
            data["error"] = {
                "code": "BROWSER_DIALOG_OPEN", "outcome_unknown": True,
                "retryable": True, "message": "private answer",
            }
        elif scenario != "missing":
            if args["action"] == "accept":
                assert args["prompt_text"] in ("", "😀" * 1024)
            else:
                assert "prompt_text" not in args
            data["effect"] = "dispatched"
        if scenario == "wrong_tab":
            data["tab_id"] = "other"
    elif name == "browser_close":
        data["closed"] = True
    elif name.startswith("browser_"):
        if sys.argv[1] == "key_failed" and name in ("browser_type", "browser_press_key"):
            failed = True
            data["error"] = {"code": "BROWSER_DISCONNECTED", "outcome_unknown": True}
        elif sys.argv[1] == "stale":
            failed = True
            data["error"] = {"code": "BROWSER_REF_STALE", "message": "private details"}
        elif sys.argv[1] != "missing":
            data.update(target_id=args["target_id"], tab_id=args.get("tab_id", "T2"), effect="dispatched")
            if "wait_ms" in args:
                waiting = args["wait_ms"] > 0
                data["wait"] = {"attempts": 2 if waiting else 0, "elapsed_ms": 10 if waiting else 0,
                                "stable": waiting, "timed_out": False}
            if sys.argv[1] == "wrong_tab":
                data["tab_id"] = "other"
    if name == "computer_use" and sys.argv[1] == "partial":
        failed = True
        data["actions"] = [{"index": 0, "outcome": "performed"}]
        data["error"] = {
            "code": "ACTION_FAILED", "message": "private details",
            "action_index": 1, "outcome_unknown": True, "retryable": False,
        }
    if name == "computer_execute" and sys.argv[1] == "unknown":
        failed = True
        data["final_outcome"] = "outcome_unknown"
        data["explanation"] = "private details"
    if sys.argv[1] == "invalid_image":
        content = [{"type": "image", "mimeType": "image/png", "data": "!!"}]
    return {"isError": failed, "content": content, "structuredContent": data}


initialized = False
for line in sys.stdin.buffer:
    request = json.loads(line)
    if request["method"] == "notifications/initialized":
        assert "id" not in request and not initialized
        initialized = True
        if sys.argv[1] == "blocked_write":
            time.sleep(30)
        continue
    assert initialized == (request["method"] != "initialize")
    response = {"jsonrpc": "2.0", "id": request["id"], "result": handle(request)}
    if initialized and sys.argv[1] == "wrong_id":
        response["id"] += 1
    if initialized and sys.argv[1] == "eof":
        break
    if initialized and sys.argv[1] == "timeout":
        time.sleep(30)
    print(json.dumps(response), flush=True)
