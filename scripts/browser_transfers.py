"""Loopback file-transfer checks for test-browser.py's isolated browser."""

import json
from pathlib import Path

from alice_computer import ToolError


def exercise_transfers(client, page, url, upload_root: Path, download_root: Path, drop_root: Path,
                       snapshot, control, rejected, check):
    first = upload_root / "upload-canary.txt"
    second = upload_root / "附件.txt"
    first.write_bytes(b"first-private-content")
    second.write_bytes("第二份内容".encode())
    sentinel = download_root / "attempted.txt"
    sentinel.write_bytes(b"preserve")
    files = [str(first), str(second)]
    drag = [drop_root / "drop-canary.txt", drop_root / "放入.txt"]
    drag[0].write_bytes(b"drop-private-content")
    drag[1].write_text("拖放内容", encoding="utf-8")
    destination = str(download_root)

    def no_secrets(data):
        visible = json.dumps(data, ensure_ascii=False)
        for hidden in (str(upload_root), destination, first.name, second.name, "first-private-content",
                       "第二份内容", "download-canary", "proposed-name.txt", sentinel.name,
                       str(drop_root), drag[0].name, drag[1].name, "drop-private-content", "拖放内容"):
            check(json.dumps(hidden, ensure_ascii=False)[1:-1] not in visible,
                  "Transfer exposed a private name, URL or file content")

    client.browser_navigate(**page, url=url + "/transfers")
    data = snapshot(client, page, "Transfers ready")
    no_secrets(data)
    uploads = [r for r in data["refs"] if "upload" in r["actions"]]
    check(len(uploads) == 2 and all(r["actions"] == ["upload"] and r["role"] == "file"
                                    for r in uploads), "Unsafe upload control")
    check({r["name"]: r["multiple"] for r in uploads} == {"Single file": False, "Multiple files": True},
          "Incorrect multiple-file capability")
    forbidden = {"File picker", "Directory", "Disabled file", "Hidden file", "Covered file"}
    check(not any(r["name"] in forbidden for r in data["refs"]), "Protected picker acquired a ref")
    downloads = {r["name"] for r in data["refs"] if "download" in r["actions"]}
    check(downloads == {"Save payload", "Redirect payload"}, "Unexpected download capabilities")
    zones = {r["name"] for r in data["refs"] if "drop_files" in r["actions"]}
    check(zones == {"Drop here", "Shadow drop", "Refuse drop", "Replace drop", "Moving drop",
                    "No copy", "Changed handler", "Changed child"},
          "Unexpected file drop zones")

    def single():
        return control(snapshot(client, page), "Single file", "upload")

    rejected("BROWSER_ACTION_UNAVAILABLE", client.browser_click, **page,
             ref=control(data, "Single file", "upload"))
    rejected("BROWSER_ACTION_UNAVAILABLE", client.browser_type, **page, ref=single(), text="ignored")
    rejected("BROWSER_ACTION_UNAVAILABLE", client.browser_download, **page,
             ref=control(snapshot(client, page), "Plain link"), destination_root=destination)
    rejected("BROWSER_ACTION_UNAVAILABLE", client.browser_set_input_files, **page,
             ref=single(), files=files)
    rejected("BROWSER_FILE_DENIED", client.browser_set_input_files, **page,
             ref=single(), files=[str(sentinel)])
    rejected("BROWSER_FILE_DENIED", client.browser_download, **page,
             ref=control(snapshot(client, page), "Save payload", "download"), destination_root=str(upload_root))

    data = snapshot(client, page)
    for count, name, expected in [(1, "Single file", "Verified single upload"),
                                  (2, "Multiple files", "Verified multiple upload")]:
        ref = control(data, name, "upload")
        response = client.browser_set_input_files(**page, ref=ref, files=files[:count]).data
        check(response["effect"] == "dispatched" and response["file_count"] == count, "Wrong upload result")
        no_secrets(response)
        rejected("BROWSER_REF_STALE", client.browser_set_input_files, **page, ref=ref, files=files[:count])
        data = snapshot(client, page, expected)
        no_secrets(data)

    def zone(name="Drop here"):
        return control(snapshot(client, page), name, "drop_files")

    rejected("BROWSER_FILE_DENIED", client.browser_drop_files, **page, ref=zone(), files=files)
    rejected("BROWSER_FILE_DENIED", client.browser_set_input_files, **page, ref=single(), files=drag)
    rejected("BROWSER_ACTION_UNAVAILABLE", client.browser_drop_files, **page, ref=single(), files=drag)
    for name in ("Covered drop", "Child drop", "Disabled child"):
        rejected("BROWSER_ACTION_UNAVAILABLE", client.browser_drop_files, **page,
                 ref=control(snapshot(client, page), name, "pointer"), files=drag)
    rejected("BROWSER_ACTION_UNAVAILABLE", client.browser_set_input_files, **page, ref=zone(), files=files)
    for name, response in [("Refuse drop", "Declined on over"), ("Replace drop", "Replaced on enter"),
                           ("Moving drop", "Moved on over"), ("No copy", "Rejected copy"),
                           ("Changed handler", "Changed on over"), ("Changed child", "Replaced inner")]:
        ref = zone(name)
        try:
            client.browser_drop_files(**page, ref=ref, files=drag)
        except ToolError as error:
            check(error.outcome_unknown and not error.retryable, "Drag interruption was reported as safe to retry")
            no_secrets(error.data)
        else:
            raise RuntimeError(f"Drop dispatched after target refused or changed in {name}")
        rejected("BROWSER_REF_STALE", client.browser_drop_files, **page, ref=ref, files=drag)
        data = snapshot(client, page, response)
        check("Unexpected drop" not in data["outline"], "A rejected zone received files")
    for count, name in enumerate(["Drop here", "Shadow drop"], 1):
        ref = zone(name)
        receipt = client.browser_drop_files(**page, ref=ref, files=drag[:count]).data
        check(receipt["effect"] == "dispatched" and receipt["file_count"] == count, "Wrong file count")
        rejected("BROWSER_REF_STALE", client.browser_drop_files, **page, ref=ref, files=drag)
        data = snapshot(client, page, f"Verified trusted drop {count}")
        no_secrets(receipt)
        no_secrets(data)
        check("Unexpected drop" not in data["outline"], "A rejected zone received files")
    print("PASS: hidden-tab file drops, separate grants, shadow DOM, declined, replaced and moving targets")

    expected = b"alice-local-download\n"
    completed = set()
    for count in (1, 2):
        ref = control(data, "Save payload", "download")
        response = client.browser_download(**page, ref=ref, destination_root=destination).data
        no_secrets(response)
        name = response["download_id"]
        check(Path(name).name == name and name not in ("", ".", "..", sentinel.name),
              "Download ID must be a private basename")
        path = download_root / name
        check(response["bytes"] == len(expected) and path not in completed and not path.is_symlink(),
              "Invalid or reused download destination")
        completed.add(path)
        check(all(p.read_bytes() == expected for p in completed), "Download bytes changed")
        rejected("BROWSER_REF_STALE", client.browser_download, **page, ref=ref, destination_root=destination)
        data = snapshot(client, page, f"Trusted download {count}")

    # The redirect targets the same resource, but its final URL differs from
    # the selected href. A click already happened, so never retry this action.
    try:
        client.browser_download(**page, ref=control(data, "Redirect payload", "download"),
                                destination_root=destination)
    except ToolError as error:
        if error.code != "BROWSER_DOWNLOAD_FAILED" or not error.outcome_unknown or error.retryable:
            raise
    else:
        raise RuntimeError("Mismatched download URL was accepted")
    check(sentinel.read_bytes() == b"preserve", "Server file name overwrote a local file")
    check(set(download_root.iterdir()) == completed | {sentinel}, "Unexpected download output")
    print("PASS: isolated single and multiple file selection, separate directory grants, stale refs, "
          "verified downloads without overwrite and rejected redirects")
