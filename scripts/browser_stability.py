"""Verify that action waits retry observation only, including both ends of a drag."""


def exercise_stability(client, page, url, snapshot, control, rejected, check):
    client.browser_navigate(**page, url=url + "/stability")
    data = snapshot(client, page, "Stability ready")
    once = control(data, "Once")
    result = client.browser_click(**page, ref=once, wait_ms=0)
    check(result.data["wait"] == {"attempts": 0, "elapsed_ms": 0, "stable": False, "timed_out": False},
          "Zero wait should use the original immediate checks")
    data = snapshot(client, page, "Count 1")

    # An unavailable target consumes the snapshot before any input. A fresh
    # snapshot is required even when the caller might expect an automatic retry.
    for wait_ms in (0, 90):
        blocked = control(data, "Always covered")
        rejected("BROWSER_TARGET_COVERED", client.browser_click, **page, ref=blocked, wait_ms=wait_ms)
        rejected("BROWSER_REF_STALE", client.browser_click, **page, ref=blocked)
        data = snapshot(client, page)
    for action, operation, extra in [
        ("type", client.browser_type, {"text": "not sent"}),
        ("press_key", client.browser_press_key, {"key": "Enter"}),
        ("pointer", client.browser_pointer, {"kind": "hover"}),
    ]:
        ref = control(data, "Resizing editor", action)
        rejected("BROWSER_TARGET_UNSTABLE", operation, **page, ref=ref, wait_ms=150, **extra)
        data = snapshot(client, page)
    rejected("BROWSER_TARGET_UNSTABLE", client.browser_pointer, **page, ref=control(data, "Drag start"),
             destination_ref=control(data, "Drag end"), kind="drag", wait_ms=150)
    data = snapshot(client, page)
    check("No accidental input" in data["outline"], "An unstable control received input or focus")

    # Mutate the original page after its snapshot without consuming its refs.
    peer = {**page, "tab_id": client.browser_tab(target_id=page["target_id"], action="new").data["tab_id"]}

    def arm(command):
        client.browser_navigate(**peer, url=url + "/stability?" + command)
        snapshot(client, peer, "Armed " + command)

    try:
        for command, name, expected in [
            ("under", "Under glass", "Glass cleared"),
            ("slide", "Slide", "Slide complete"),
            ("temporary", "Temporary editor", "Edited hello"),
        ]:
            ref = control(data, name, "type" if command == "temporary" else "click")
            arm(command)
            if command == "temporary":
                result = client.browser_type(**page, ref=ref, text="hello", wait_ms=2500)
            else:
                result = client.browser_click(**page, ref=ref)
            wait = result.data["wait"]
            check(wait["stable"] and not wait["timed_out"] and wait["attempts"] > 3 and wait["elapsed_ms"] >= 40,
                  f"Did not wait for {command}: {wait}")
            data = snapshot(client, page, expected)
        original = control(data, "Replaced control")
        arm("replace")
        rejected("BROWSER_REF_STALE", client.browser_click, **page, ref=original)
        data = snapshot(client, page, "Replaced with identical label")
        check("No accidental input" in data["outline"], "Input reached a moving or replaced control")
    finally:
        client.browser_tab(**peer, action="close")
    print("PASS: stable geometry, transient overlays, disabled controls, bounded waits and no input replay")
