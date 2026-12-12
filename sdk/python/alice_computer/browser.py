"""Request and result types for the Chromium tools."""

import os
import re
from typing import Literal, NamedTuple, Optional, TypedDict, Union, get_args


class BrowserTab(TypedDict):
    tab_id: str
    title: str
    url: str


class BrowserTabs(TypedDict):
    target_id: str
    tabs: list[BrowserTab]
    tabs_truncated: bool


class NewProfile(TypedDict):
    mode: Literal["isolated_new"]


class NamedProfile(TypedDict):
    mode: Literal["isolated_named"]
    name: str


class ExistingProfile(TypedDict):
    mode: Literal["existing"]


BrowserProfile = Union[NewProfile, NamedProfile, ExistingProfile]
BrowserKey = Literal[
    "Enter", "Tab", "Shift+Tab", "Escape", "Backspace", "Delete",
    "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End", "Space",
]


class BrowserLifecycle(TypedDict):
    process_ends_with_session: bool
    profile_persists_after_session: bool


class _BrowserLifecycleResult(TypedDict, total=False):
    lifecycle: BrowserLifecycle


class PreparedBrowser(BrowserTabs, _BrowserLifecycleResult):
    tab_id: str
    profile: Literal["isolated_new", "isolated_named", "existing"]
    headless: Optional[bool]


class _WindowMetadata(TypedDict, total=False):
    class_name: str


class BrowserWindow(_WindowMetadata):
    id: str
    title: str
    process_id: Optional[int]
    bounds: dict
    screen_id: Optional[str]
    active: bool


class BrowserDesktop(TypedDict):
    target_id: str
    tab_id: str
    window_id: str
    active: bool
    tab_visible: bool
    window: BrowserWindow


BrowserEventKind = Literal["tab_opened", "tab_changed", "tab_closed", "request", "response", "finished", "failed"]


class _EventMetadata(TypedDict, total=False):
    origin: str
    request_id: str
    method: str
    resource_type: str
    status: int
    duration_ms: int
    encoded_bytes: int
    from_disk_cache: bool


class BrowserEvent(_EventMetadata):
    seq: int
    kind: BrowserEventKind
    tab_id: str


class BrowserEventsStarted(TypedDict):
    target_id: str
    active: Literal[True]
    tab_id: Optional[str]
    network: bool
    next_after: int


class BrowserEventsRead(BrowserEventsStarted):
    events: list[BrowserEvent]
    has_more: bool
    dropped: int
    timed_out: bool
    tabs_truncated: bool
    network_partial: bool


class BrowserEventsStopped(TypedDict):
    target_id: str
    active: Literal[False]


class _BrowserRefOptions(TypedDict, total=False):
    pointer_kinds: list[str]
    multiple: bool


class _BrowserRefInfo(TypedDict):
    ref: str
    role: str
    name: str
    frame_depth: int
    shadow_depth: int


class BrowserContentRef(_BrowserRefInfo, total=False):
    origin: str


BrowserRefAction = Literal["click", "pointer", "type", "press_key", "upload", "drop_files", "download"]


class BrowserRef(_BrowserRefInfo, _BrowserRefOptions):
    actions: list[BrowserRefAction]


class BrowserCoverage(TypedDict):
    frames: int
    shadow_roots: int
    skipped_frames: int


class _BrowserFrameInfo(TypedDict, total=False):
    frame_origin: str


class BrowserSnapshot(_BrowserFrameInfo):
    title: str
    outline: str
    refs: list[BrowserRef]
    content_refs: list[BrowserContentRef]
    continuation: Optional[str]
    truncated: bool
    coverage: BrowserCoverage


class BrowserWait(TypedDict):
    timed_out: bool
    attempts: int


class _BrowserWaitResult(TypedDict, total=False):
    wait: BrowserWait


class BrowserState(BrowserTabs, _BrowserWaitResult):
    tab_id: str
    snapshot: BrowserSnapshot


class BrowserActionWait(BrowserWait):
    elapsed_ms: int
    stable: bool


class _BrowserActionWaitResult(TypedDict, total=False):
    wait: BrowserActionWait


class BrowserDispatch(_BrowserActionWaitResult):
    target_id: str
    tab_id: str
    effect: Literal["dispatched"]


class BrowserUpload(BrowserDispatch):
    file_count: int


class BrowserDownload(BrowserDispatch):
    download_id: str
    bytes: int


class BrowserClosed(TypedDict):
    closed: Literal[True]


class BrowserDialog(TypedDict):
    dialog_id: str
    kind: Literal["alert", "prompt", "confirm", "beforeunload"]
    message: str


class BrowserDialogState(TypedDict):
    target_id: str
    tab_id: str
    dialog: Optional[BrowserDialog]


def _prepare_args(allow_launch: bool, profile: Optional[BrowserProfile], headless: Optional[bool]) -> dict:
    args = {"allow_launch": allow_launch}
    if headless is not None:
        if allow_launch is not True or type(headless) is not bool:
            raise ValueError("headless requires an isolated browser and a boolean")
        args["headless"] = headless
    if profile is None:
        if allow_launch is not True:
            raise ValueError("An isolated browser requires allow_launch=True")
        return args
    if not isinstance(profile, dict):
        raise ValueError("Invalid browser profile")
    mode = profile.get("mode")
    if mode == "isolated_named":
        name = profile.get("name")
        if (set(profile) != {"mode", "name"} or not isinstance(name, str)
                or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]{0,47}", name)):
            raise ValueError("Invalid named browser profile")
    elif mode not in ("isolated_new", "existing") or set(profile) != {"mode"}:
        raise ValueError("Invalid browser profile")
    if allow_launch is not (mode != "existing"):
        raise ValueError("allow_launch must match the browser profile")
    return {**args, "profile": dict(profile)}


class _BrowserBinding(NamedTuple):
    """Keep IDs independent of the mutable reply. Never cache page content."""

    target_id: str
    profile: str
    headless: Optional[bool]
    tab_ids: frozenset[str]


def _confirmed_binding(data: dict, args: dict, previous: Optional[_BrowserBinding]) -> _BrowserBinding:
    if not isinstance(data.get("tabs"), list):
        raise ValueError
    tab_ids = frozenset(tab["tab_id"] for tab in data["tabs"])
    if not all(isinstance(tab, str) and tab.strip() for tab in tab_ids) or data["tab_id"] not in tab_ids:
        raise ValueError
    if "target_id" in args:
        if previous and (previous.target_id != args["target_id"] or previous.tab_ids & tab_ids):
            raise ValueError
        mode = previous.profile if previous else data["profile"]
        if data["target_id"] == args["target_id"] or mode not in ("isolated_new", "isolated_named", "existing"):
            raise ValueError
    else:
        mode = args.get("profile", {}).get("mode", "isolated_new")
    headless = data["headless"]
    if "target_id" in args:
        expected = previous.headless if previous else headless
    else:
        expected = None if mode == "existing" else args.get("headless", True)
    if (data.get("profile") != mode or headless is not expected
            or (headless is not None if mode == "existing" else type(headless) is not bool)
            or not isinstance(data.get("target_id"), str) or not data["target_id"].strip()):
        raise ValueError
    if "lifecycle" in data:
        lifecycle = data["lifecycle"]
        if (lifecycle["process_ends_with_session"] is not (mode != "existing")
                or lifecycle["profile_persists_after_session"] is not (mode != "isolated_new")):
            raise ValueError
    return _BrowserBinding(data["target_id"], mode, headless, tab_ids)


def _check_wait(wait_ms: Optional[int]) -> None:
    if wait_ms is not None and (type(wait_ms) is not int or not 0 <= wait_ms <= 10_000):
        raise ValueError("wait_ms must be an integer between 0 and 10000")


def _check_snapshot_options(
    tab_id: Optional[str], query: Optional[str], max_elements: Optional[int], include_screenshot: Optional[bool],
    wait_ms: Optional[int], scope_ref: Optional[str], continuation: Optional[str],
) -> None:
    options = (query, max_elements, include_screenshot, wait_ms, scope_ref, continuation)
    if tab_id is None and any(x is not None for x in options):
        raise ValueError("Browser snapshot options require tab_id")
    if tab_id is not None and (not isinstance(tab_id, str) or not tab_id.strip()):
        raise ValueError("Invalid browser tab_id")
    if continuation is not None:
        if not isinstance(continuation, str) or not continuation.strip():
            raise ValueError("Invalid browser continuation")
        if any(x is not None for x in (scope_ref, query, max_elements, wait_ms)):
            raise ValueError("A continuation accepts only tab identity and include_screenshot")
    if scope_ref is not None:
        if not isinstance(scope_ref, str) or not scope_ref.strip() or wait_ms is not None:
            raise ValueError("Provide a nonempty scope_ref without wait_ms")
    if wait_ms is not None:
        if not isinstance(query, str) or not query.strip():
            raise ValueError("wait_ms requires a browser tab_id and a nonempty query")
        _check_wait(wait_ms)
    if max_elements is not None and (type(max_elements) is not int or not 1 <= max_elements <= 256):
        raise ValueError("max_elements must be an integer between 1 and 256")


def _absolute_path(value: Union[str, os.PathLike]) -> str:
    path = os.fspath(value)
    if not isinstance(path, str) or "\0" in path or not os.path.isabs(path):
        raise ValueError("An absolute file path is required")
    try:
        path.encode("utf-8")
    except UnicodeEncodeError:
        raise ValueError("Invalid UTF-8 file path") from None
    return path


def _confirmed_page(data: dict, args: dict) -> dict:
    page = {key: args[key] for key in ("target_id", "tab_id")}
    if any(data.get(k) != v for k, v in page.items()):
        raise ValueError
    return page


def _desktop_result(data: dict, args: dict) -> dict:
    page = _confirmed_page(data, args)
    window_id, window = data["window_id"], data["window"]
    if (not isinstance(window_id, str) or not window_id.strip() or window["id"] != window_id
            or type(data["active"]) is not bool or data["active"] is not window["active"]
            or type(data["tab_visible"]) is not bool):
        raise ValueError
    return {**page, "window_id": window_id, "window": window,
            "active": data["active"], "tab_visible": data["tab_visible"]}


def _uint(value: object) -> bool:
    return type(value) is int and 0 <= value < 2**53


def _check_events(
    target_id: str, action: str, tab_id: Optional[str], network: Optional[bool],
    after: Optional[int], limit: Optional[int], wait_ms: Optional[int],
) -> None:
    if not isinstance(target_id, str) or not target_id.strip() or action not in ("start", "read", "stop"):
        raise ValueError("Browser events require a target_id and start, read or stop")
    if action != "start" and (tab_id is not None or network is not None):
        raise ValueError("Only start accepts tab_id and network")
    if tab_id is not None and (not isinstance(tab_id, str) or not tab_id.strip()):
        raise ValueError("Invalid browser tab_id")
    if network is not None and type(network) is not bool:
        raise ValueError("network must be a boolean")
    if action != "read" and any(x is not None for x in (after, limit, wait_ms)):
        raise ValueError("Only read accepts after, limit and wait_ms")
    if after is not None and not _uint(after):
        raise ValueError("after must be an integer between 0 and 9007199254740991")
    if limit is not None and (type(limit) is not int or not 1 <= limit <= 256):
        raise ValueError("limit must be an integer between 1 and 256")
    _check_wait(wait_ms)


def _events_result(data: dict, args: dict) -> dict:
    """Expose only event metadata, even if a server also returns raw traffic."""
    action = args["action"]
    if data["target_id"] != args["target_id"] or data["active"] is not (action != "stop"):
        raise ValueError
    reply = {key: data[key] for key in ("target_id", "active")}
    if action == "stop":
        return reply
    tab, network, cursor = data["tab_id"], data["network"], data["next_after"]
    if ((tab is not None and (not isinstance(tab, str) or not tab.strip()))
            or type(network) is not bool or not _uint(cursor)):
        raise ValueError
    reply.update(tab_id=tab, network=network, next_after=cursor)
    if action == "start":
        if tab != args["tab_id"] or network != (args["network"] or False) or cursor != 0:
            raise ValueError
        return reply
    flags = ("has_more", "timed_out", "tabs_truncated", "network_partial")
    events = data["events"]
    if (not isinstance(events, list) or len(events) > (args["limit"] or 64)
            or not _uint(data["dropped"]) or any(type(data[k]) is not bool for k in flags)):
        raise ValueError
    previous = args["after"] or 0
    filtered = []
    for event in events:
        seq, kind, tab_id = event["seq"], event["kind"], event["tab_id"]
        if (not _uint(seq) or seq <= previous or kind not in get_args(BrowserEventKind)
                or (not network and not kind.startswith("tab_"))
                or not isinstance(tab_id, str) or not tab_id.strip() or (tab is not None and tab_id != tab)):
            raise ValueError
        meta = {"seq": seq, "kind": kind, "tab_id": tab_id}
        for key in ("origin", "request_id", "method", "resource_type"):
            if key in event:
                if not isinstance(event[key], str):
                    raise ValueError
                meta[key] = event[key]
        if "origin" in event and not re.fullmatch(r"https?://[^/@?#\s]+", event["origin"]):
            raise ValueError
        for key in ("status", "duration_ms", "encoded_bytes"):
            if key in event:
                if not _uint(event[key]):
                    raise ValueError
                meta[key] = event[key]
        if "from_disk_cache" in event:
            if type(event["from_disk_cache"]) is not bool:
                raise ValueError
            meta["from_disk_cache"] = event["from_disk_cache"]
        filtered.append(meta)
        previous = seq
    if cursor != previous:
        raise ValueError
    return {**reply, **{k: data[k] for k in flags}, "events": filtered, "dropped": data["dropped"]}


def _file_result(data: dict, args: dict) -> dict:
    page = _confirmed_page(data, args)
    if data.get("effect") != "dispatched":
        raise ValueError
    if "files" in args:
        if type(data["file_count"]) is not int or data["file_count"] != len(args["files"]):
            raise ValueError
        return {**page, "effect": "dispatched", "file_count": data["file_count"]}
    file_id = data["download_id"]
    if (not isinstance(file_id, str) or file_id in (".", "..") or not re.fullmatch(r"[A-Za-z0-9_.-]+", file_id)
            or type(data["bytes"]) is not int or data["bytes"] < 0):
        raise ValueError
    return {**page, "effect": "dispatched", "download_id": file_id, "bytes": data["bytes"]}


def _dialog_result(data: dict, args: dict) -> dict:
    """Only return the confirmed fields from the page requested by the caller."""
    page = _confirmed_page(data, args)
    if args["action"] != "inspect":
        if data.get("effect") != "dispatched":
            raise ValueError
        return {**page, "effect": "dispatched"}
    dialog = data["dialog"]
    if dialog is not None:
        if not (
            isinstance(dialog, dict)
            and isinstance(dialog.get("dialog_id"), str) and dialog["dialog_id"]
            and dialog.get("kind") in ("alert", "prompt", "confirm", "beforeunload")
            and isinstance(dialog.get("message"), str)
        ):
            raise ValueError
        dialog = {key: dialog[key] for key in ("dialog_id", "kind", "message")}
    return {**page, "dialog": dialog}
