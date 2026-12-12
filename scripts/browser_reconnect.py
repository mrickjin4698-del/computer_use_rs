"""Drop a single acknowledgement on a dedicated loopback test browser."""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import select
import socket
import socketserver
import tempfile
import threading
from unittest.mock import patch

from alice_computer import Computer, ToolError


def _read_exact(sock, length):
    data = bytearray()
    while len(data) < length:
        chunk = sock.recv(length - len(data))
        if not chunk:
            raise EOFError
        data.extend(chunk)
    return data


def _forward_click_frame(client, browser):
    # Only enabled around this fixture's click. Read a complete masked frame
    # even if it spans TCP packets, and forward the original bytes unchanged.
    header = _read_exact(client, 2)
    length = header[1] & 127
    if length in (126, 127):
        extended = _read_exact(client, 2 if length == 126 else 8)
        header.extend(extended)
        length = int.from_bytes(extended, "big")
    if not header[1] & 128 or length > 65536:
        raise RuntimeError("Unexpected fixture frame")
    mask = _read_exact(client, 4)
    body = _read_exact(client, length)
    browser.sendall(header + mask + body)
    if header[0] != 0x81:
        return False
    command = json.loads(bytes(byte ^ mask[i % 4] for i, byte in enumerate(body)))
    return (command.get("method") == "Input.dispatchMouseEvent"
            and command.get("params", {}).get("type") == "mouseReleased")


@contextmanager
def _relay(port):
    armed = threading.Event()
    dropped = threading.Event()
    stop = threading.Event()
    connections = []

    class Relay(socketserver.BaseRequestHandler):
        def handle(self):
            connections.append(None)
            client = self.request
            client.settimeout(4)
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=4) as browser:
                    while not stop.is_set():
                        for source in select.select([client, browser], [], [], 0.1)[0]:
                            if source is client and armed.is_set():
                                if _forward_click_frame(client, browser):
                                    armed.clear()
                                    # The input reached Chromium. Withhold the reply
                                    # from this peer only, leaving the owner connected.
                                    if browser.recv(65536):
                                        dropped.set()
                                    return
                                continue
                            data = source.recv(65536)
                            if not data:
                                return
                            (browser if source is client else client).sendall(data)
            except (EOFError, ConnectionError):
                return

    with socketserver.TCPServer(("127.0.0.1", 0), Relay) as server:
        thread = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            yield server.server_address[1], armed, dropped, connections
        finally:
            stop.set()
            server.shutdown()
            thread.join()


def exercise_reconnect(binary: Path, url: str, check, snapshot, control, rejected):
    check(re.fullmatch(r"http://127\.0\.0\.1:[0-9]+", url), "Expected a loopback fixture")

    def connect():
        return Computer(binary, binary.parent / "unused-desktop-sidecar")

    def binding(data):
        return {key: data[key] for key in ("target_id", "tab_id")}

    with tempfile.TemporaryDirectory() as root:
        with patch.dict(os.environ, {"ALICE_COMPUTER_BROWSER_PROFILE_ROOT": root}), connect() as owner:
            original = binding(owner.browser_prepare(
                allow_launch=True, profile={"mode": "isolated_named", "name": "reconnect"}).data)
            owner.browser_navigate(**original, url=url + "/")
            snapshot(owner, original, "Fixture ready")
            port_file, = Path(root).glob("*/DevToolsActivePort")
            port, path = port_file.read_text().splitlines()
            check(1024 <= int(port) <= 65535 and re.fullmatch(r"/devtools/browser/[\da-fA-F-]{36}", path),
                  "Expected an isolated browser port file")
            with _relay(int(port)) as (local, armed, dropped, connections):
                endpoint = f"ws://127.0.0.1:{local}{path}"
                with patch.dict(os.environ, {"ALICE_COMPUTER_BROWSER_WS_ENDPOINT": endpoint}), connect() as peer:
                    old = binding(peer.browser_prepare(allow_launch=False, profile={"mode": "existing"}).data)
                    search = control(snapshot(peer, old, "Fixture ready"), "Search", "type")
                    peer.browser_type(**old, ref=search, text="你好 café", replace=True)
                    apply = control(snapshot(peer, old, "Typed correctly"), "Apply")
                    armed.set()
                    try:
                        peer.browser_click(**old, ref=apply)
                    except ToolError as error:
                        check(dropped.is_set() and error.code == "BROWSER_OUTCOME_UNKNOWN"
                              and error.outcome_unknown and not error.retryable, "Lost click reply was not ambiguous")
                    else:
                        raise RuntimeError("Expected a lost click reply")
                    snapshot(owner, original, "Applied 1")
                    rejected("BROWSER_DISCONNECTED", peer.browser_click, **old, ref=apply)
                    rejected("BROWSER_DISCONNECTED", peer.get_browser_state, **old)
                    check(len(connections) == 1, "An action implicitly reconnected")
                    new = binding(peer.browser_reconnect(target_id=old["target_id"]).data)
                    check(len(connections) == 2 and all(old[k] != new[k] for k in old), "Reconnect reused a binding")
                    rejected("BROWSER_TARGET_STALE", peer.get_browser_state, **old)
                    rejected("BROWSER_TAB_STALE", peer.get_browser_state,
                             target_id=new["target_id"], tab_id=old["tab_id"])
                    snapshot(peer, new, "Applied 1")
                    rejected("BROWSER_REF_STALE", peer.browser_click, **new, ref=apply)
                    fresh = control(snapshot(peer, new, "Applied 1"), "Apply")
                    peer.browser_click(**new, ref=fresh)
                    snapshot(peer, new, "Applied 2")
            snapshot(owner, original, "Applied 2")
    print("PASS: lost input reply, explicit reconnect, fresh bindings and no automatic input replay")
