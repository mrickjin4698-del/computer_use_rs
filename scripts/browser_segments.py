"""Exercise scoped browser reads and single-use cursors on the loopback fixture."""


def exercise_segments(client, page, url, snapshot, control, rejected, check):
    def region(data, name):
        matches = [r for r in data["content_refs"] if r["name"] == name]
        check(len(matches) == 1 and "actions" not in matches[0], "Invalid read-only region")
        return matches[0]["ref"]

    def results():
        root = snapshot(client, page)
        return snapshot(client, page, scope_ref=region(root, "Results"), max_elements=2)

    def pages(data):
        seen = set()
        for _ in range(12):
            refs = {r["ref"] for r in data["refs"] + data["content_refs"]}
            check(not seen.intersection(refs), "A continuation reused a previous reference")
            seen.update(refs)
            yield data
            cursor = data.get("continuation")
            if cursor is None:
                check(not data["truncated"], "Traversal stopped before the last page")
                return
            check(data["truncated"] and cursor not in seen, "Invalid continuation")
            seen.add(cursor)
            data = snapshot(client, page, continuation=cursor)
        raise RuntimeError("Snapshot pagination did not terminate")

    client.browser_navigate(**page, url=url + "/segments")
    data = snapshot(client, page, "Segments ready")
    section = region(data, "Results")
    rejected("BROWSER_REF_STALE", client.browser_click, **page, ref=section)
    expected = [f"Entry {index}" for index in range(1, 8)]
    scoped = list(pages(results()))
    check([len(p["refs"]) for p in scoped] == [2, 2, 2, 1], "Scoped page size changed")
    check([r["name"] for p in scoped for r in p["refs"]] == expected, "Missing or repeated results")
    outline = "".join(p["outline"] for p in scoped)
    check("Only in results" in outline and "Entry outside" not in outline and "After long text" not in outline,
          "Scoped outline included siblings")

    filtered = snapshot(client, page, query="eNtRy", max_elements=3)
    matched = list(pages(filtered))
    check([len(p["refs"]) for p in matched] == [3, 3, 2], "Filtered limit lost on continuation")
    check([r["name"] for p in matched for r in p["refs"]] == ["Entry outside", *expected],
          "Filtered traversal lost its query or order")
    boundary = snapshot(client, page, query="x😄分")
    check("x😄分" in boundary["outline"], "Query spanning a text chunk boundary was lost")

    for stale_cursor in (True, False):
        earlier = results()
        cursor = earlier["continuation"]
        snapshot(client, page, continuation=cursor)
        if stale_cursor:
            rejected("BROWSER_REF_STALE", client.get_browser_state, **page, continuation=cursor)
        else:
            rejected("BROWSER_REF_STALE", client.browser_click, **page, ref=control(earlier, "Entry 1"))

    article = region(snapshot(client, page), "Long text")
    text_pages = list(pages(snapshot(client, page, scope_ref=article)))
    check(len(text_pages) >= 3 and all(not p["refs"] for p in text_pages[:-1]), "Missing pure text pages")
    last = text_pages[-1]
    ref = control(last, "After long text")
    combined = "".join(p["outline"] for p in text_pages)
    expected_text = "x" * 1023 + "😄" + "分页" * 15000 + "End"
    check(combined.partition("[" + ref + "]")[0].rstrip("\n") == expected_text,
          "A long text node was repeated, split incorrectly or truncated")
    check(len(last["refs"]) == 1, "Control following a long text node appeared more than once")

    # Change the DOM from another tab so no input on the original tab can
    # consume its cursor. Wait for an acknowledgement instead of sleeping.
    cursor = results()["continuation"]
    other = client.browser_tab(target_id=page["target_id"], action="new").data["tab_id"]
    peer = {**page, "tab_id": other}
    try:
        client.browser_navigate(**peer, url=url + "/segments?change")
        snapshot(client, peer, "Change confirmed")
        rejected("BROWSER_REF_STALE", client.get_browser_state, **page, continuation=cursor)
        snapshot(client, page, "Updated entry")
    finally:
        client.browser_tab(**peer, action="close")
    print("PASS: scoped and filtered pagination, stale cursors and controls, long Unicode text and DOM changes")
