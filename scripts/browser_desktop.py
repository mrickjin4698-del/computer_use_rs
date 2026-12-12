"""Opt-in only. Use an isolated visible browser and the real desktop sidecar."""
import sys


def exercise_desktop(client, url, snapshot, control, rejected, check):
    ready = client.browser_prepare(allow_launch=True, headless=False).data
    check(ready["headless"] is False, "Expected a visible test browser")
    target = ready["target_id"]
    page = {"target_id": target, "tab_id": ready["tab_id"]}
    try:
        client.browser_navigate(**page, url=url + "/desktop")
        snapshot(client, page, "Desktop bridge ready")
        first = client.browser_desktop(**page, action="inspect").data
        check(first["window"]["process_id"] and first["tab_visible"], "No visible browser window")
        peer = {**page, "tab_id": client.browser_tab(target_id=target, action="new").data["tab_id"]}
        client.browser_navigate(**peer, url=url + "/desktop")
        snapshot(client, peer, "Desktop bridge ready")
        activated = client.browser_desktop(**peer, action="activate").data
        window = first["window_id"]
        check(activated["window_id"] == window and activated["tab_visible"], "Could not activate second tab")
        check(not client.browser_desktop(**page, action="inspect").data["tab_visible"],
              "Page spoofed its visibility")
        guarded = dict(window_id=window, browser_target_id=target, browser_tab_id=page["tab_id"],
                       execution_mode="background_only" if sys.platform == "darwin" else "takeover_only")
        action = [{"type": "type", "text": "Native"}]
        rejected("BROWSER_TAB_NOT_VISIBLE", client.act, actions=action, **guarded)
        active = client.browser_desktop(**page, action="activate").data
        check(active["window_id"] == window and active["tab_visible"], "Could not restore first tab")
        rejected("BROWSER_WINDOW_MISMATCH", client.act, actions=action,
                 **{**guarded, "window_id": "not-the-browser"})
        print("PASS: isolated visible browser, native window mapping, tab activation and hidden-tab rejection",
              flush=True)
        if sys.platform != "darwin":
            check(active["active"], "Windows input requires the fixture in the foreground")
        data = snapshot(client, page)
        client.browser_click(**page, ref=control(data, "Bridge input"))
        data = snapshot(client, page)
        client.browser_type(**page, ref=control(data, "Bridge input", "type"), text="CDP-", replace=True)
        stale = control(snapshot(client, page, "Editing"), "Verify")
        client.act(actions=action, **guarded)
        rejected("BROWSER_REF_STALE", client.browser_click, **page, ref=stale)
        fresh = snapshot(client, page, "Native input received")
        client.browser_click(**page, ref=control(fresh, "Verify"))
        snapshot(client, page, "Round trip complete")
        print("PASS: CDP focus, scoped native text, stale ref rejection and CDP verification")
    finally:
        client.browser_close(target_id=target)
