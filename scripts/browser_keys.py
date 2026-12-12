"""Browser keyboard acceptance checks against the loopback fixture."""

from alice_computer import ToolError


def exercise_keys(client, page, url, snapshot, control, rejected, check):
    client.browser_navigate(**page, url=url + "/keys")
    ready = snapshot(client, page, "Keyboard ready")
    stale = control(ready, "Editor", "press_key")
    snapshot(client, page)
    rejected("BROWSER_REF_STALE", client.browser_press_key, **page, ref=stale, key="Enter")

    editor = control(snapshot(client, page), "Editor", "type")
    result = client.browser_type(**page, ref=editor, text="aZ7 !?", mode="keystrokes", replace=True)
    check(result.data["effect"] == "dispatched", "No typing acknowledgement")
    view = snapshot(client, page, "Trusted replacement verified")
    for field, key, expected in [
        ("Editor", "ArrowLeft", "Caret moved left"),
        ("Editor", "Backspace", "Backspace edited text"),
        ("Editor", "Enter", "Enter released"),
        ("Editor", "Tab", "Tab moved forward"),
        ("Next field", "Shift+Tab", "Tab moved back"),
    ]:
        ref = control(view, field, "press_key")
        result = client.browser_press_key(**page, ref=ref, key=key)
        check(result.data["effect"] == "dispatched", "No key acknowledgement")
        view = snapshot(client, page, expected)

    client.browser_type(**page, ref=control(view, "Cancel key", "type"), text="x", mode="keystrokes")
    view = snapshot(client, page, "Default prevented")

    # A focus change can interrupt a sequence after the first character.
    # Verify the page without replaying the partially delivered input.
    for field, expected in [("Move on down", "Moved during keydown"), ("Move on up", "Moved during keyup"),
                            ("Move without cancel", "Moved without cancel")]:
        ref = control(view, field, "type")
        try:
            client.browser_type(**page, ref=ref, text="abc", mode="keystrokes")
        except ToolError as error:
            if error.code != "BROWSER_OUTCOME_UNKNOWN" or not error.outcome_unknown or error.retryable:
                raise
        else:
            raise RuntimeError("Keystrokes continued after focus moved")
        view = snapshot(client, page, expected)
        check("Other field untouched" in view["outline"], "Another field received redirected keystrokes")
    print("PASS: trusted keystrokes, editing, tab order and interrupted focus")
