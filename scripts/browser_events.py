"""Exercise CDP discovery and passive network events against loopback pages."""

import json


def exercise_events(client, page, url, snapshot, control, rejected, check):
    target = page["target_id"]

    def events(action, **options):
        result = client.browser_events(target_id=target, action=action, **options).data
        check("private-canary" not in json.dumps(result), "Private event data leaked")
        check(result["target_id"] == target, "Wrong event binding")
        return result

    def click(label):
        client.browser_click(**page, ref=control(snapshot(client, page), label))

    rejected("BROWSER_EVENTS_INACTIVE", client.browser_events, target_id=target, action="read")
    rejected("BROWSER_TAB_STALE", client.browser_events, target_id=target, action="start", tab_id="stale")
    started = events("start", network=True)
    check(started["network"] and started["tab_id"] is None and started["next_after"] == 0,
          "Listener was not initialized")
    rejected("BROWSER_EVENTS_ACTIVE", client.browser_events, target_id=target, action="start")
    rejected("INVALID_ARGUMENTS", client.browser_events, target_id=target, action="read", after=999999)
    address = url + "/events?private-canary#private-canary"
    client.browser_navigate(**page, url=address)
    snapshot(client, page, "Events ready")
    other = client.browser_tab(target_id=target, action="new").data["tab_id"]
    peer = {**page, "tab_id": other}
    client.browser_navigate(**peer, url=address)
    snapshot(client, peer, "Events ready")
    click("Send requests")
    snapshot(client, page, "Requests done")
    client.browser_tab(**peer, action="close")

    # Even a page gone before the next getTargets result must have an
    # opening and closing pair in the journal, with one consistent ID.
    click("Brief popup")
    snapshot(client, page, "Popup closed")
    first = events("read", limit=1)
    check(first["has_more"] and first["next_after"] == 1, "Missing first page")
    check(first["events"] == events("read", after=0, limit=1)["events"], "Event reads were destructive")
    records = list(first["events"])
    cursor = first["next_after"]
    for _ in range(64):
        batch = events("read", after=cursor, limit=3)
        check(not batch["dropped"] and not batch["tabs_truncated"], "Unexpected event truncation")
        records.extend(batch["events"])
        cursor = batch["next_after"]
        if not batch["has_more"]:
            break
    check(not batch["has_more"] and [r["seq"] for r in records] == list(range(1, cursor + 1)),
          "Missing, repeated or reordered event")
    check(all(r.get("origin", url) == url for r in records), "Event contained a full URL")
    for tab in (page["tab_id"], other):
        kinds = [r["kind"] for r in records if r["tab_id"] == tab]
        check("tab_changed" in kinds and "request" in kinds, "Missing per-tab events")
        if tab == other:
            check(kinds[0] == "tab_opened" and kinds[-1] == "tab_closed", "Wrong tab lifecycle")
    popups = {r["tab_id"] for r in records if r["kind"] == "tab_opened" and r["tab_id"] != other}
    check(len(popups) == 1 and any(r["kind"] == "tab_closed" and r["tab_id"] in popups for r in records),
          "Missed the short-lived popup")

    for verb, status in (("GET", 404), ("POST", 501)):
        responses = [r for r in records if r.get("status") == status and r["kind"] == "response"]
        check(len(responses) == 1, f"Missing request response for HTTP {status}")
        group = [r for r in records if r.get("request_id") == responses[0]["request_id"]]
        check([r["kind"] for r in group] == ["request", "response", "finished"]
              and group[0]["method"] == verb and group[0]["resource_type"] == "Fetch"
              and all(r["tab_id"] == page["tab_id"] for r in group), "Broken HTTP lifecycle")
        check(group[1].get("from_disk_cache") is False, "Local fetch had no confirmed cache status")
        for key in ("duration_ms", "encoded_bytes"):
            value = group[2].get(key)
            check(type(value) is int and 0 <= value < 2**53, f"Missing or invalid {key}")
    failures = [r for r in records if r["kind"] == "failed"]
    check(any(type(r.get("duration_ms")) is int and 0 <= r["duration_ms"] < 2**53 for r in failures)
          and all("encoded_bytes" not in r for r in failures), "Missing or invalid failed request metrics")
    check(not events("stop")["active"], "Listener did not stop")
    rejected("BROWSER_EVENTS_INACTIVE", client.browser_events, target_id=target, action="read")

    # Tab-only monitoring must not leak events from a peer or any networking.
    started = events("start", tab_id=page["tab_id"])
    check(not started["network"] and started["tab_id"] == page["tab_id"], "Wrong subscription scope")
    peer["tab_id"] = client.browser_tab(target_id=target, action="new").data["tab_id"]
    client.browser_navigate(**peer, url=address)
    client.browser_tab(**peer, action="close")
    click("Send requests")
    snapshot(client, page, "Requests done")
    idle = events("read", wait_ms=75)
    check(idle["timed_out"] and idle["next_after"] == 0 and not idle["events"],
          "Peer or disabled network events escaped scope")
    click("Delayed change")
    result = events("read", wait_ms=3000)
    check(not result["timed_out"] and result["events"] and all(
        r["kind"] == "tab_changed" and r["tab_id"] == page["tab_id"] for r in result["events"]),
        "Long poll missed the delayed change")
    events("stop")
    # Network observation may also be restricted to a single selected tab.
    events("start", tab_id=page["tab_id"], network=True)
    peer["tab_id"] = client.browser_tab(target_id=target, action="new").data["tab_id"]
    client.browser_navigate(**peer, url=address)
    snapshot(client, peer, "Events ready")
    client.browser_tab(**peer, action="close")
    client.browser_navigate(**page, url=url + "/events?selected")
    snapshot(client, page, "Events ready")
    scoped = events("read")
    check(not scoped["network_partial"] and all(r["tab_id"] == page["tab_id"] for r in scoped["events"])
          and any(r["kind"] == "request" for r in scoped["events"]), "Bad network subscription scope")
    events("stop")
    print("PASS: scoped CDP events, transient tabs, redacted requests, HTTP metrics, failure, paging and long polling")
