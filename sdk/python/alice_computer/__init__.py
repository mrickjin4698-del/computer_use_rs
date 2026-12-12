"""Local, synchronous Alice Computer driver. No implicit retries or ID rebinding."""

from __future__ import annotations

import base64
import math
import os
import re
from dataclasses import dataclass, field
from typing import Any, Generic, Literal, Mapping, Optional, Sequence, TypeVar, Union, get_args, overload

from ._transport import ComputerError, Stdio, TransportError
from .browser import (
    BrowserClosed, BrowserDesktop, BrowserDialogState, BrowserDispatch, BrowserDownload,
    BrowserEventsRead, BrowserEventsStarted, BrowserEventsStopped, BrowserKey, BrowserProfile,
    BrowserState, BrowserTabs, BrowserUpload, ExistingProfile, NamedProfile, NewProfile,
    PreparedBrowser, _BrowserBinding, _absolute_path, _check_events, _check_snapshot_options, _check_wait,
    _confirmed_binding, _confirmed_page, _desktop_result, _dialog_result, _events_result, _file_result, _prepare_args,
)

__all__ = ["Computer", "ComputerError", "Result", "ToolError", "TransportError"]
_PROTOCOL = "2024-11-05"
_EXE = ".exe" if os.name == "nt" else ""
_Path = Union[str, os.PathLike]
_Data = TypeVar("_Data", bound=Mapping[str, Any], covariant=True)
_OMITTED: Any = object()


def _mode(value: str) -> str:
    if value not in ("background_only", "background_preferred", "takeover_only"):
        raise ValueError("Invalid execution_mode")
    return value


def _capture_target(value: Optional[str]) -> None:
    if not isinstance(value, str) or not value.strip():
        raise ValueError("Capture requires a non-empty ID")


def _file_selection(files: Sequence[_Path]) -> list[str]:
    if isinstance(files, (str, bytes)) or not isinstance(files, Sequence) or not 1 <= len(files) <= 32:
        raise ValueError("Expected 1 to 32 files")
    # Snapshot the selection before calling any user-defined __fspath__.
    selected = tuple(files)
    if not 1 <= len(selected) <= 32:
        raise ValueError("Expected 1 to 32 files")
    try:
        return [_absolute_path(file) for file in selected]
    except (OSError, TypeError, ValueError):
        # A PathLike implementation may include private paths in its exception.
        pass
    raise ValueError("Expected absolute UTF-8 file paths")


@dataclass(frozen=True)
class Result(Generic[_Data]):
    """Structured tool output plus the decoded image, if present."""

    data: _Data = field(repr=False)
    png: Optional[bytes] = field(default=None, repr=False)

    @property
    def capture_id(self) -> Optional[str]:
        metadata = self.data.get("screenshot") or self.data.get("metadata") or {}
        return metadata.get("capture_id") if isinstance(metadata, dict) else None


class ToolError(ComputerError):
    """A server failure. Check actions for partial progress before proceeding."""

    def __init__(self, data: dict):
        self.data = data
        error = data.get("error", {})
        outcome = data.get("final_outcome")
        self.code = error.get("code", outcome or "TOOL_ERROR")
        self.message = error.get("message", data.get("explanation", ""))
        self.actions = data.get("actions", [])
        self.action_index = error.get("action_index")
        self.outcome_unknown = (
            error.get("outcome_unknown") is True
            or outcome == "outcome_unknown"
            or any(action.get("outcome") == "outcome_unknown" for action in self.actions)
        )
        self.retryable = not self.outcome_unknown and not self.actions and error.get("retryable") is True
        # Explanations can include desktop content. Keep them out of tracebacks.
        super().__init__(f"Alice Computer tool failed ({self.code})")

    def _redacted(self) -> ToolError:
        code = str(self.code)
        if not re.fullmatch(r"[A-Z][A-Z0-9_]{0,95}|-?[0-9]+", code):
            code = "TOOL_ERROR"
        return ToolError({"error": {
            "code": code, "outcome_unknown": self.outcome_unknown, "retryable": False,
        }})


class Computer:
    """One context owns one local MCP process and its session-scoped IDs."""

    def __init__(
        self,
        mcp_path: _Path = "target/release/alice-computer-mcp" + _EXE,
        sidecar_path: Optional[_Path] = None,
        *,
        execution_mode: str = "background_preferred",
        timeout: float = 45,
    ):
        if sidecar_path is None:
            sidecar_path = os.path.join(os.path.dirname(mcp_path), "alice-computer" + _EXE)
        self._mode = _mode(execution_mode)
        self._window_capture = False
        self._browser_binding: Optional[_BrowserBinding] = None
        self._stdio = Stdio([os.fspath(mcp_path), "--sidecar", os.fspath(sidecar_path)], timeout)

    def __enter__(self) -> Computer:
        self._stdio.start()
        try:
            result = self._request("initialize", {
                "protocolVersion": _PROTOCOL,
                "capabilities": {},
                "clientInfo": {"name": "alice-computer-python", "version": "0.1.0"},
            })
            if result.get("protocolVersion") != _PROTOCOL:
                raise TransportError("Unsupported MCP protocol version")
            capabilities = result.get("capabilities")
            experimental = capabilities.get("experimental") if isinstance(capabilities, dict) else None
            self._window_capture = isinstance(experimental, dict) and isinstance(experimental.get("alice/windowCapture"), dict)
            self._stdio.request("notifications/initialized", {}, notification=True)
            return self
        except BaseException:
            self.close()
            raise

    def __exit__(self, exc_type, exc_value, traceback):
        self.close()

    def close(self) -> None:
        self._stdio.close()

    def _request(self, method: str, params: dict, *, modifies: bool = False) -> dict:
        reply = self._stdio.request(method, params, modifies=modifies)
        if "error" in reply:
            error = reply["error"]
            try:
                raise ToolError(error.get("structuredContent", {"error": error}))
            except (TypeError, AttributeError):
                self.close()
                raise TransportError("Invalid MCP error", outcome_unknown=modifies) from None
        return reply["result"]

    def tools(self) -> list[dict]:
        """Get current argument schemas without starting the native sidecar."""
        tools = self._request("tools/list", {}).get("tools")
        if not isinstance(tools, list):
            self.close()
            raise TransportError("Invalid MCP tools list")
        return tools

    def _call(self, name: str, **arguments) -> Result:
        scoped = ((name == "computer_screenshot" and "window_id" in arguments)
                  or (name == "computer_observe" and arguments.get("screenshot_scope") == "window"))
        if scoped and not self._window_capture:
            raise ToolError({"error": {"code": "UNSUPPORTED", "message": "MCP lacks isolated window capture"}})
        desktop_action = name in ("computer_use", "computer_execute")
        inspecting = (name in ("browser_dialog", "browser_desktop") and arguments.get("action") == "inspect"
                      or name == "browser_events" and arguments.get("action") == "read")
        modifies = desktop_action or (name.startswith("browser_") and not inspecting)
        if desktop_action:
            mode = arguments.get("execution_mode")
            arguments["execution_mode"] = self._mode if mode is None else _mode(mode)
        params = {"name": name, "arguments": {k: v for k, v in arguments.items() if v is not None}}
        result = self._request("tools/call", params, modifies=modifies)
        try:
            data = result["structuredContent"]
            if not isinstance(data, dict) or not isinstance(result["isError"], bool):
                raise ValueError
            if result["isError"]:
                raise ToolError(data)
            if (name.startswith("browser_") or name == "get_browser_state") and (
                "error" in data or data.get("outcome_unknown") or data.get("final_outcome") == "outcome_unknown"
            ):
                raise ValueError
            if name == "browser_dialog":
                return Result(_dialog_result(data, arguments))
            if name == "browser_desktop":
                return Result(_desktop_result(data, arguments))
            if name == "browser_events":
                return Result(_events_result(data, arguments))
            if name in ("browser_prepare", "browser_reconnect"):
                self._browser_binding = _confirmed_binding(data, arguments, self._browser_binding)
                return Result(data)
            if name in ("browser_set_input_files", "browser_drop_files", "browser_download"):
                return Result(_file_result(data, arguments))
            elif name == "browser_close":
                if data.get("closed") is not True:
                    raise ValueError
                self._browser_binding = None
            elif name.startswith("browser_"):
                if data.get("effect") != "dispatched" or not data.get("tab_id"):
                    raise ValueError
                if arguments.get("tab_id") is None:
                    if data.get("target_id") != arguments["target_id"]:
                        raise ValueError
                else:
                    _confirmed_page(data, arguments)
            elif name == "get_browser_state":
                if data.get("target_id") != arguments["target_id"] or data.get("tab_id") != arguments["tab_id"]:
                    raise ValueError
            png = None
            for content in result["content"]:
                if content["type"] == "image":
                    if png is not None or content["mimeType"] != "image/png":
                        raise ValueError
                    png = base64.b64decode(content["data"], validate=True)
            if scoped:
                frame = data["metadata" if name == "computer_screenshot" else "screenshot"]
                if frame.get("capture_scope") != "window" or frame.get("capture_window_id") != arguments["window_id"]:
                    raise ValueError
                if name == "computer_screenshot" or arguments.get("include_screenshot"):
                    if not png or not isinstance(frame.get("capture_id"), str) or not frame["capture_id"]:
                        raise ValueError
                elif png is not None:
                    raise ValueError
            return Result(data, png)
        except (KeyError, TypeError, ValueError, AttributeError):
            self.close()
            raise TransportError("Invalid MCP tool result", outcome_unknown=modifies) from None

    def health(self) -> Result:
        return self._call("computer_health")

    @overload
    def browser_prepare(
        self, *, allow_launch: Literal[True], profile: Optional[Union[NewProfile, NamedProfile]] = None,
        headless: Optional[bool] = None,
    ) -> Result[PreparedBrowser]: ...

    @overload
    def browser_prepare(
        self, *, allow_launch: Literal[False], profile: ExistingProfile,
    ) -> Result[PreparedBrowser]: ...

    def browser_prepare(
        self, *, allow_launch: bool, profile: Optional[BrowserProfile] = None, headless: Optional[bool] = None,
    ) -> Result[PreparedBrowser]:
        """Launch an isolated browser or attach to the host-authorized existing one."""
        return self._call("browser_prepare", **_prepare_args(allow_launch, profile, headless))

    def browser_reconnect(self, *, target_id: str) -> Result[PreparedBrowser]:
        """Explicitly reconnect to the running browser and obtain new target and tab IDs."""
        if not isinstance(target_id, str) or not target_id.strip():
            raise ValueError("Browser reconnect requires target_id")
        return self._call("browser_reconnect", target_id=target_id)

    def browser_desktop(
        self, *, target_id: str, tab_id: str, action: Literal["inspect", "activate"],
    ) -> Result[BrowserDesktop]:
        """Resolve or activate the native window for a visible isolated browser tab."""
        if (action not in ("inspect", "activate")
                or not all(isinstance(i, str) and i.strip() for i in (target_id, tab_id))):
            raise ValueError("Browser desktop requires a target_id, tab_id and inspect or activate")
        return self._call("browser_desktop", target_id=target_id, tab_id=tab_id, action=action)

    @overload
    def browser_events(
        self, *, target_id: str, action: Literal["start"], tab_id: Optional[str] = None,
        network: Optional[bool] = None,
    ) -> Result[BrowserEventsStarted]: ...

    @overload
    def browser_events(
        self, *, target_id: str, action: Literal["read"], after: Optional[int] = None,
        limit: Optional[int] = None, wait_ms: Optional[int] = None,
    ) -> Result[BrowserEventsRead]: ...

    @overload
    def browser_events(self, *, target_id: str, action: Literal["stop"]) -> Result[BrowserEventsStopped]: ...

    def browser_events(
        self, *, target_id: str, action: Literal["start", "read", "stop"], tab_id: Optional[str] = None,
        network: Optional[bool] = None, after: Optional[int] = None, limit: Optional[int] = None,
        wait_ms: Optional[int] = None,
    ) -> Result[Union[BrowserEventsStarted, BrowserEventsRead, BrowserEventsStopped]]:
        """Start a tab listener, read after an event sequence number or stop listening."""
        _check_events(target_id, action, tab_id, network, after, limit, wait_ms)
        return self._call("browser_events", target_id=target_id, action=action, tab_id=tab_id,
                          network=network, after=after, limit=limit, wait_ms=wait_ms)

    @overload
    def get_browser_state(self, *, target_id: str, tab_id: None = None) -> Result[BrowserTabs]: ...

    @overload
    def get_browser_state(
        self, *, target_id: str, tab_id: str, query: Optional[str] = None,
        max_elements: Optional[int] = None, include_screenshot: Optional[bool] = None,
        wait_ms: Optional[int] = None,
    ) -> Result[BrowserState]: ...

    @overload
    def get_browser_state(
        self, *, target_id: str, tab_id: str, scope_ref: str, query: Optional[str] = None,
        max_elements: Optional[int] = None, include_screenshot: Optional[bool] = None,
    ) -> Result[BrowserState]: ...

    @overload
    def get_browser_state(
        self, *, target_id: str, tab_id: str, continuation: str, include_screenshot: Optional[bool] = None,
    ) -> Result[BrowserState]: ...

    def get_browser_state(
        self, *, target_id: str, tab_id: Optional[str] = None, query: Optional[str] = None,
        max_elements: Optional[int] = None, include_screenshot: Optional[bool] = None,
        wait_ms: Optional[int] = None, scope_ref: Optional[str] = None, continuation: Optional[str] = None,
    ) -> Result[BrowserTabs]:
        """List tabs or read a tab, a scoped region or the next page of a snapshot."""
        _check_snapshot_options(tab_id, query, max_elements, include_screenshot, wait_ms, scope_ref, continuation)
        return self._call(
            "get_browser_state", target_id=target_id, tab_id=tab_id,
            query=query, max_elements=max_elements, include_screenshot=include_screenshot, wait_ms=wait_ms,
            scope_ref=scope_ref, continuation=continuation,
        )

    def browser_navigate(self, *, target_id: str, tab_id: str, url: str) -> Result[BrowserDispatch]:
        return self._call("browser_navigate", target_id=target_id, tab_id=tab_id, url=url)

    def browser_click(
        self, *, target_id: str, tab_id: str, ref: str, wait_ms: Optional[int] = None,
    ) -> Result[BrowserDispatch]:
        _check_wait(wait_ms)
        return self._call("browser_click", target_id=target_id, tab_id=tab_id, ref=ref, wait_ms=wait_ms)

    def _browser_file(self, name: str, *, target_id: str, tab_id: str, ref: str, **args) -> Result:
        if not all(isinstance(x, str) and x.strip() for x in (target_id, tab_id, ref)):
            raise ValueError("Browser file actions require a target_id, tab_id and ref")
        try:
            return self._call(name, target_id=target_id, tab_id=tab_id, ref=ref, **args)
        except ToolError as error:
            # Discard raw diagnostics, including arguments echoed by a server.
            failure = error._redacted()
        raise failure

    def _browser_upload(
        self, name: Literal["browser_set_input_files", "browser_drop_files"], *,
        target_id: str, tab_id: str, ref: str, files: Sequence[_Path],
    ) -> Result[BrowserUpload]:
        return self._browser_file(
            name, target_id=target_id, tab_id=tab_id, ref=ref,
            files=_file_selection(files),
        )

    def browser_set_input_files(
        self, *, target_id: str, tab_id: str, ref: str, files: Sequence[_Path],
    ) -> Result[BrowserUpload]:
        """Set an isolated browser file input to 1–32 host-approved files."""
        return self._browser_upload("browser_set_input_files", target_id=target_id, tab_id=tab_id, ref=ref, files=files)

    def browser_drop_files(
        self, *, target_id: str, tab_id: str, ref: str, files: Sequence[_Path],
    ) -> Result[BrowserUpload]:
        """Drop 1–32 approved file copies onto a main-document drop_files ref. Verify acceptance on the page."""
        return self._browser_upload("browser_drop_files", target_id=target_id, tab_id=tab_id, ref=ref, files=files)

    def browser_download(
        self, *, target_id: str, tab_id: str, ref: str, destination_root: _Path,
    ) -> Result[BrowserDownload]:
        """Save a main-document same-origin download under an approved directory."""
        return self._browser_file(
            "browser_download", target_id=target_id, tab_id=tab_id, ref=ref,
            destination_root=_absolute_path(destination_root),
        )

    def browser_type(
        self, *, target_id: str, tab_id: str, ref: str, text: str, replace: Optional[bool] = None,
        mode: Optional[Literal["insert_text", "keystrokes"]] = None, wait_ms: Optional[int] = None,
    ) -> Result[BrowserDispatch]:
        """Insert Unicode text or dispatch 1–256 printable ASCII keystrokes without fallback."""
        _check_wait(wait_ms)
        if mode not in (None, "insert_text", "keystrokes") or not isinstance(text, str):
            raise ValueError("Invalid browser typing mode or text")
        if mode == "keystrokes" and not re.fullmatch(r"[\x20-\x7e]{1,256}", text):
            raise ValueError("Keystrokes require 1 to 256 printable ASCII characters")
        return self._call(
            "browser_type", target_id=target_id, tab_id=tab_id, ref=ref, text=text, replace=replace, mode=mode,
            wait_ms=wait_ms,
        )

    def browser_press_key(
        self, *, target_id: str, tab_id: str, ref: str, key: BrowserKey, wait_ms: Optional[int] = None,
    ) -> Result[BrowserDispatch]:
        """Focus the referenced control and send one supported browser key."""
        _check_wait(wait_ms)
        if not all(isinstance(x, str) and x.strip() for x in (target_id, tab_id, ref)):
            raise ValueError("A browser key requires a target_id, tab_id and focusable ref")
        if key not in get_args(BrowserKey):
            raise ValueError("Unsupported browser key")
        return self._call("browser_press_key", target_id=target_id, tab_id=tab_id, ref=ref, key=key, wait_ms=wait_ms)

    @overload
    def browser_pointer(
        self, *, target_id: str, tab_id: str, ref: str, kind: Literal["drag"], destination_ref: str,
        wait_ms: Optional[int] = None,
    ) -> Result[BrowserDispatch]: ...

    @overload
    def browser_pointer(
        self, *, target_id: str, tab_id: str, ref: str,
        kind: Literal["hover", "right_click", "double_click", "scroll"],
        delta_x: Optional[int] = None, delta_y: Optional[int] = None, wait_ms: Optional[int] = None,
    ) -> Result[BrowserDispatch]: ...

    def browser_pointer(
        self, *, target_id: str, tab_id: str, ref: str,
        kind: Literal["hover", "right_click", "double_click", "scroll", "drag"],
        delta_x: Optional[int] = None, delta_y: Optional[int] = None, destination_ref: Optional[str] = None,
        wait_ms: Optional[int] = None,
    ) -> Result[BrowserDispatch]:
        """Drag needs two distinct controls in one frame of the latest tab snapshot."""
        _check_wait(wait_ms)
        if kind == "drag":
            if (not isinstance(ref, str) or not ref.strip()
                    or not isinstance(destination_ref, str) or not destination_ref.strip()
                    or destination_ref == ref):
                raise ValueError("Drag requires distinct ref and destination_ref")
            if delta_x is not None or delta_y is not None:
                raise ValueError("Drag takes no scroll deltas")
        elif destination_ref is not None:
            raise ValueError("Only drag accepts destination_ref")
        return self._call(
            "browser_pointer", target_id=target_id, tab_id=tab_id, ref=ref,
            kind=kind, delta_x=delta_x, delta_y=delta_y, destination_ref=destination_ref,
            wait_ms=wait_ms,
        )

    def browser_tab(
        self, *, target_id: str, action: Literal["new", "close"], tab_id: Optional[str] = None,
    ) -> Result[BrowserDispatch]:
        if action == "close" and not tab_id:
            raise ValueError("Closing a browser tab requires tab_id")
        if action == "new" and tab_id is not None:
            raise ValueError("Opening a browser tab takes no tab_id")
        return self._call("browser_tab", target_id=target_id, action=action, tab_id=tab_id)

    def browser_close(self, *, target_id: str) -> Result[BrowserClosed]:
        return self._call("browser_close", target_id=target_id)

    @overload
    def browser_dialog(
        self, *, target_id: str, tab_id: str, action: Literal["inspect"],
    ) -> Result[BrowserDialogState]: ...

    @overload
    def browser_dialog(
        self, *, target_id: str, tab_id: str, action: Literal["accept"],
        dialog_id: str, prompt_text: Optional[str] = None,
    ) -> Result[BrowserDispatch]: ...

    @overload
    def browser_dialog(
        self, *, target_id: str, tab_id: str, action: Literal["dismiss"], dialog_id: str,
    ) -> Result[BrowserDispatch]: ...

    def browser_dialog(
        self, *, target_id: str, tab_id: str, action: Literal["inspect", "accept", "dismiss"],
        dialog_id: Optional[str] = None, prompt_text: Optional[str] = None,
    ) -> Result[Union[BrowserDialogState, BrowserDispatch]]:
        """Inspect a page dialog, or act on its current ID. Only prompts can accept text."""
        if action == "inspect":
            if dialog_id is not None:
                raise ValueError("Inspect takes no dialog_id")
        elif action not in ("accept", "dismiss") or not isinstance(dialog_id, str) or not dialog_id.strip():
            raise ValueError("Accept and dismiss require a dialog_id")
        if prompt_text is not None:
            if action != "accept" or not isinstance(prompt_text, str):
                raise ValueError("prompt_text requires an accept action on a prompt")
            try:
                size = len(prompt_text.encode("utf-8"))
            except UnicodeEncodeError:
                raise ValueError("Invalid UTF-8 prompt_text") from None
            if size > 4096:
                raise ValueError("prompt_text exceeds 4096 UTF-8 bytes")
        try:
            return self._call(
                "browser_dialog", target_id=target_id, tab_id=tab_id,
                action=action, dialog_id=dialog_id, prompt_text=prompt_text,
            )
        except ToolError as error:
            if prompt_text is None:
                raise
            # Keep diagnostic payloads from echoing a prompt answer.
            raise error._redacted() from None

    def observe(
        self,
        *,
        window_id: Optional[str] = None,
        semantic: bool = False,
        capabilities: bool = False,
        display_metadata: Optional[bool] = None,
        screenshot_metadata: bool = False,
        include_screenshot: bool = False,
        screenshot_scope: Optional[Literal["display", "window"]] = None,
        max_depth: Optional[int] = None,
        max_elements: Optional[int] = None,
        compact: Optional[bool] = None,
        query: Optional[dict] = None,
        wait_ms: Optional[int] = None,
    ) -> Result:
        """Use screenshot_scope="window" to isolate window_id on macOS or Windows. Default images cover the display."""
        if screenshot_scope not in (None, "display", "window"):
            raise ValueError("Invalid screenshot_scope")
        if screenshot_scope == "window":
            _capture_target(window_id)
            if not (include_screenshot or screenshot_metadata):
                raise ValueError("Window capture requires include_screenshot or screenshot_metadata")
        return self._call(
            "computer_observe", window_id=window_id, semantic=semantic,
            capabilities=capabilities, display_metadata=display_metadata,
            screenshot_metadata=screenshot_metadata, screenshot_scope=screenshot_scope,
            include_screenshot=include_screenshot, max_depth=max_depth,
            max_elements=max_elements, compact=compact, query=query, wait_ms=wait_ms,
        )

    def screenshot(self, *, screen_id: Optional[str] = None, window_id: str = _OMITTED) -> Result:
        """Capture a display or isolate one window on macOS and Windows, even when covered."""
        if window_id is not _OMITTED:
            _capture_target(window_id)
            if screen_id is not None:
                raise ValueError("Choose either window_id or screen_id")
            return self._call("computer_screenshot", window_id=window_id)
        if screen_id is not None:
            _capture_target(screen_id)
        return self._call("computer_screenshot", screen_id=screen_id)

    def validate(self, *, window_id: Optional[str] = None, element_id: Optional[str] = None) -> Result:
        return self._call("computer_validate", window_id=window_id, element_id=element_id)

    def act(
        self,
        actions: list[dict],
        *,
        window_id: Optional[str] = None,
        browser_target_id: Optional[str] = None,
        browser_tab_id: Optional[str] = None,
        capture_id: Optional[str] = None,
        execution_mode: Optional[str] = None,
        include_screenshot: Optional[bool] = None,
        include_action_details: bool = False,
    ) -> Result:
        """Submit one batch. A capture_id binds exactly one pointer action."""
        if browser_target_id is not None or browser_tab_id is not None:
            ids = (window_id, browser_target_id, browser_tab_id)
            if not all(isinstance(v, str) and v.strip() for v in ids):
                raise ValueError("Browser input requires window_id, browser_target_id and browser_tab_id together")
            if not any(step.get("type") not in ("wait", "screenshot") for step in actions):
                raise ValueError("Browser-bound batches require a desktop input action")
        return self._call(
            "computer_use", actions=actions, window_id=window_id, capture_id=capture_id,
            browser_target_id=browser_target_id, browser_tab_id=browser_tab_id,
            execution_mode=execution_mode,
            include_screenshot=include_screenshot, include_action_details=include_action_details,
        )

    def click(
        self, x: float, y: float, *, capture_id: str, button: str = "left", window_id: Optional[str] = None,
        browser_target_id: Optional[str] = None, browser_tab_id: Optional[str] = None,
    ) -> Result:
        """Click in the latest PNG's pixel space. Refuse unbound coordinates."""
        if not isinstance(capture_id, str) or not capture_id:
            raise ValueError("click requires a capture_id from the current PNG")
        return self.act([{"type": "click", "x": x, "y": y, "button": button}], capture_id=capture_id,
                        window_id=window_id, browser_target_id=browser_target_id, browser_tab_id=browser_tab_id)

    def open_files(self, *, window_id: str, files: Sequence[_Path]) -> Result:
        """Ask the running app owning window_id to open approved file copies."""
        return self._desktop_files("open_files", window_id, files)

    def drop_files(self, *, window_id: str, files: Sequence[_Path], x: float, y: float) -> Result:
        """Deliver copies to a receiver at window-local points on macOS or physical pixels on Windows."""
        if any(type(v) not in (int, float) or not math.isfinite(v) or v < 0 for v in (x, y)):
            raise ValueError("Expected finite non-negative window coordinates")
        return self._desktop_files("drop_files", window_id, files, x=x, y=y)

    def _desktop_files(
        self, operation: Literal["open_files", "drop_files"], window_id: str,
        files: Sequence[_Path], **point: float,
    ) -> Result:
        if not isinstance(window_id, str) or not window_id.strip():
            raise ValueError("Desktop file delivery requires a window_id")
        intent = {"operation": operation, "target_window_id": window_id, "files": _file_selection(files), **point}
        try:
            receipt = self.execute(
                intent, execution_mode="background_only", strategy="pixel_only", fallback_policy="deny",
            )
        except ToolError as error:
            failure = error._redacted()
        else:
            verified = operation == "drop_files"
            data = receipt.data
            verification = data.get("verification")
            detail = verification.get("detail") if isinstance(verification, dict) else None
            if (data.get("final_outcome") != "performed" or data.get("fallback_used") is not False
                    or "error" in data or data.get("outcome_unknown") or receipt.png is not None
                    or not isinstance(verification, dict) or verification.get("verified") is not verified
                    or detail not in (f"backend=mac-native; route=background_{operation}",
                                      f"backend=win-native; route=background_{operation}")):
                self.close()
                raise TransportError("Invalid desktop file receipt", outcome_unknown=True)
            # Only return the confirmation. An adapter can echo paths in other fields.
            return Result({"final_outcome": "performed", "fallback_used": False,
                           "verification": {"detail": detail, "verified": verified}})
        raise failure

    def execute(
        self,
        intent: dict,
        *,
        execution_mode: Optional[str] = None,
        strategy: str = "prefer_semantic",
        fallback_policy: str = "deny",
    ) -> Result:
        """Submit a single computer_execute intent with explicit strategy and policy."""
        return self._call(
            "computer_execute", intent=intent, execution_mode=execution_mode,
            strategy=strategy, fallback_policy=fallback_policy,
        )
