"""Synchronous, single-flight stdio transport for alice-computer-mcp."""

from __future__ import annotations

import json
import math
import os
import signal
import subprocess
import threading
from concurrent.futures import Future, TimeoutError
from contextlib import suppress
from queue import SimpleQueue


class ComputerError(Exception):
    """Base class for driver and transport errors."""

    outcome_unknown: bool


class TransportError(ComputerError):
    """The session is unusable. Never replay an action after losing its reply."""

    def __init__(self, message: str, *, outcome_unknown: bool = False):
        super().__init__(message)
        self.outcome_unknown = outcome_unknown


def _serve_stdio(process: subprocess.Popen, requests: SimpleQueue) -> None:
    # Both writes and reads can block on a full pipe, including on Windows.
    # Keep the streams on one worker so shutdown never waits for a stream lock.
    # Closing stdin can encounter a second broken pipe while flushing on abort.
    with suppress(OSError), process.stdout, process.stdin:
        while (request := requests.get()) is not None:
            packet, notification, reply = request
            try:
                process.stdin.write(packet)
                process.stdin.flush()
                if notification:
                    reply.set_result({})
                    continue
                line = process.stdout.readline(256 * 1024 * 1024)
                if not line.endswith(b"\n"):
                    raise ValueError("missing or oversized MCP response")
                reply.set_result(json.loads(line))
            except (OSError, ValueError, RecursionError):
                reply.set_exception(TransportError("Lost or invalid MCP response"))
                return
            finally:
                # Do not keep a screenshot or input text alive between calls.
                del packet, reply, request
                line = None


class Stdio:
    def __init__(self, command: list[str], timeout: float):
        if not math.isfinite(timeout) or not 0 < timeout <= threading.TIMEOUT_MAX:
            raise ValueError("timeout must be a positive finite number of seconds")
        self.timeout = timeout
        self._command = command
        self._requests = SimpleQueue()
        self._lock = threading.RLock()
        self._process = None
        self._id = 0

    def start(self) -> None:
        with self._lock:
            if self._process is not None or self._id:
                raise RuntimeError("Create a new Computer for a new session")
            try:
                self._process = subprocess.Popen(
                    self._command,
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.DEVNULL,
                    start_new_session=os.name == "posix",
                )
            except OSError as exc:
                raise TransportError("Could not start alice-computer-mcp") from exc
            self._worker = threading.Thread(
                target=_serve_stdio, args=(self._process, self._requests), daemon=True
            )
            self._worker.start()

    def close(self, *, abort: bool = False) -> None:
        with self._lock:
            process, self._process = self._process, None
            if process is None:
                return
            self._requests.put(None)  # idle worker closes stdin, signalling EOF
            try:
                process.wait(timeout=0 if abort else 1)
            except subprocess.TimeoutExpired:
                # Also stop a stuck sidecar in our private Unix process group.
                try:
                    if os.name == "posix":
                        os.killpg(process.pid, signal.SIGKILL)
                    else:
                        process.kill()
                except ProcessLookupError:
                    pass
                process.wait(timeout=1)
            self._worker.join(timeout=1)

    def request(
        self, method: str, params: dict, *, modifies: bool = False, notification: bool = False
    ) -> dict:
        with self._lock:
            if self._process is None:
                raise RuntimeError("Use an open Computer context")
            message = {"jsonrpc": "2.0", "method": method, "params": params}
            if not notification:
                self._id += 1
                message["id"] = self._id
            packet = json.dumps(message, ensure_ascii=False, allow_nan=False).encode("utf-8") + b"\n"
            reply = Future()
            try:
                self._requests.put((packet, notification, reply))
                response = reply.result(timeout=self.timeout)
                if notification:
                    return response
                if (
                    not isinstance(response, dict)
                    or response.get("jsonrpc") != "2.0"
                    or type(response.get("id")) is not int
                    or response["id"] != self._id
                    or ("result" in response) == ("error" in response)
                    or not isinstance(response.get("result", response.get("error")), dict)
                ):
                    raise TransportError("Invalid MCP response envelope")
                return response
            except (TimeoutError, TransportError) as exc:
                self.close(abort=True)
                message = "MCP request timed out" if isinstance(exc, TimeoutError) else str(exc)
                raise TransportError(message, outcome_unknown=modifies) from None
            except BaseException:
                self.close(abort=True)
                raise
