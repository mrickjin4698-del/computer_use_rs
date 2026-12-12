"""Real, local AppKit fixtures. Requires a release build and an unlocked idle desktop."""
from contextlib import ExitStack
import argparse
import ctypes
import json
import os
import plistlib
from pathlib import Path
import secrets
import select
import socket
import subprocess
import sys
import tempfile
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "sdk/python"))
from alice_computer import Computer, ToolError  # noqa: E402


def check(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def read_report(app, command=None):
    if command:
        print(command, file=app.stdin, flush=True)
    check(select.select([app.stdout], [], [], 5)[0], "Missing fixture callback")
    return app.stdout.readline().strip().rsplit(" ", 1)


def response(app, command=None):
    result, state = read_report(app, command)
    check(state == "safe", f"Desktop changed at {result}: {state}")
    return result


def expect(app, result, command=None):
    received = response(app, command)
    check(received == result, f"Expected {result}, received {received!r}")


def check_queue(app, endpoint, sample):
    # Only this fixture trusts the test runner. Exercise stale requests at the
    # receiving boundary without moving a window or switching foreground apps.
    win, front, width, height = response(app, "binding").split()
    message = dict(window_id=int(win), foreground_pid=int(front), width=float(width),
                   height=float(height), x=180, y=135, files=[str(sample)])

    def deliver(*, disconnect=False, queue_abandoned=False, **changes):
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(5)
            client.connect(endpoint)
            client.sendall((json.dumps({**message, **changes}) + "\n").encode())
            if queue_abandoned:
                # Leave a complete request in the listen backlog while the
                # first one waits for the blocked main thread.
                deliver(disconnect=True)
            if not disconnect:
                with client.makefile("rb") as reply:
                    return json.loads(reply.readline())["status"]

    check(deliver(foreground_pid=app.pid) == "unavailable", "Stale foreground accepted")
    check(deliver(width=message["width"] + 1) == "unavailable", "Resized window accepted")
    expect(app, "paused", "pause")
    check(deliver(queue_abandoned=True) == "unavailable", "Expired request accepted")
    expect(app, "0 0 0", "counts")
    # Positive control with the same sender, target and sample.
    check(deliver() == "unknown", "Missing refusal after queue recovered")
    expect(app, "refuse")
    expect(app, "0 1 0", "counts")
    print("PASS: stale foreground, resize, disconnected and expired senders refused before callbacks")


def exercise(executable, folder, include_open=False):
    root = folder / "approved"
    root.mkdir(mode=0o700)
    token = secrets.token_hex(16)
    files = [root / "原稿.txt", root / "second.txt"]
    for index, path in enumerate(files):
        path.write_text(token + str(index), encoding="utf-8")
    refused = root / "refuse.txt"
    refused.write_text("refuse", encoding="utf-8")
    outside = folder / "outside"
    outside.write_text("private", encoding="utf-8")
    alias = root / "alias"
    alias.symlink_to(outside)
    endpoint = str(folder / "drop.sock")
    sidecar = ROOT / "target/release/alice-computer"
    binary = ROOT / "target/release/alice-computer-mcp"
    with ExitStack() as stack:
        def fixture(endpoint, trusted=sidecar):
            app = stack.enter_context(subprocess.Popen(
                [executable, endpoint, trusted, token], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True))
            stack.callback(lambda: app.terminate() if app.poll() is None else None)
            expect(app, "ready")
            return app

        # The macOS Python launcher and the running executable can differ.
        runner = ctypes.create_string_buffer(4096)
        check(ctypes.CDLL(None).proc_pidpath(os.getpid(), runner, len(runner)) > 0, "No runner path")
        probe = str(folder / "probe.sock")
        target, other = fixture(endpoint), fixture(probe, os.fsdecode(runner.value))
        env = {"ALICE_COMPUTER_DESKTOP_FILE_ROOT": str(root), "ALICE_COMPUTER_DESKTOP_DROP_SOCKET": endpoint,
               "ALICE_COMPUTER_DESKTOP_OPEN_APP": str(executable.parents[2])}
        with patch.dict(os.environ, env), Computer(binary, sidecar) as driver:
            windows = driver.observe().data["windows"]

            def bound(app):
                window, = [w for w in windows if w["process_id"] == app.pid]
                check(not window["active"], "Fixture should remain inactive")
                return window["id"]

            win, wrong = bound(target), bound(other)

            def reject(action, *, code="BACKGROUND_UNAVAILABLE", **kwargs):
                try:
                    action(**kwargs)
                except ToolError as error:
                    check(error.code == code, f"Expected {code}, got {error.code}")
                    check(error.outcome_unknown == (code == "FILE_DELIVERY_UNKNOWN") and not error.retryable,
                          f"Wrong certainty for {error.code}")
                    check(str(folder) not in str(error.data), "Error disclosed file paths")
                else:
                    raise RuntimeError("Unexpected file delivery")

            center = dict(window_id=win, x=180, y=135)
            for path in (outside, alias):
                reject(driver.drop_files, **center, files=[path], code="FILE_DELIVERY_FAILED")
            reject(driver.drop_files, window_id=wrong, x=180, y=135, files=files)
            reject(driver.drop_files, window_id=win, x=12, y=100, files=files)
            expect(target, "0 0 0", "counts")
            receipt = driver.drop_files(**center, files=files)
            check(receipt.data["verification"]["verified"], "Missing view receipt")
            expect(target, "drop")
            expect(target, "0 1 1", "counts")
            reject(driver.drop_files, **center, files=[refused], code="FILE_DELIVERY_UNKNOWN")
            expect(target, "refuse")
            expect(target, "0 2 1", "counts")
            expect(other, "0 0 0", "counts")
            expect(target, "stopped", "stop")
            reject(driver.drop_files, **center, files=files)
            print("PASS: registered view received Unicode files, rejected a drop without replay, wrong PID and point refused", flush=True)
            # Launch Services chooses by bundle URL. Never guess between two instances.
            reject(driver.open_files, window_id=wrong, files=files)
            expect(other, "0 0 0", "counts")
            expect(target, "0 2 1", "counts")
        expect(target, "released", "released")
        target.communicate("finish\n", timeout=3)
        for grant in ("", str(folder / "wrong.app")):
            with patch.dict(os.environ, env, ALICE_COMPUTER_DESKTOP_OPEN_APP=grant), Computer(binary, sidecar) as driver:
                windows = driver.observe().data["windows"]
                reject(driver.open_files, window_id=bound(other), files=files)
                expect(other, "0 0 0", "counts")
        with tempfile.TemporaryDirectory(dir=folder) as temp:
            sample = Path(temp) / "refuse.txt"
            sample.write_text("refuse", encoding="utf-8")
            check_queue(other, probe, sample)
        expect(other, "released", "released")
        print("PASS: app grants enforced, copies released, foreground, pointer and general clipboard unchanged", flush=True)
        if include_open:
            # Launch Services may activate the recipient despite activates=false.
            # In that case require a non-retryable unknown AND independent
            # confirmation that this recipient actually became the foreground.
            changed = False
            with patch.dict(os.environ, env), Computer(binary, sidecar) as driver:
                windows = driver.observe().data["windows"]
                try:
                    receipt = driver.open_files(window_id=bound(other), files=files)
                except ToolError as error:
                    check(error.code == "FILE_DELIVERY_UNKNOWN" and error.outcome_unknown and not error.retryable,
                          f"Unexpected document error: {error.code}")
                    changed = True
                else:
                    check(not receipt.data["verification"]["verified"], "Document delivery claimed import")

                def document_report(result, command=None):
                    actual, state = read_report(other, command)
                    check(actual == result, f"Expected {result}, received {actual}")
                    return state

                states = [document_report("open"), document_report("1 1 0", "counts")]
            states.append(document_report("released", "released"))
            effects = {item for state in states for item in state.split(",")} - {"safe"}
            check(effects <= {"recipient-front", "activated"} and bool(effects) == changed,
                  f"Unexpected or unreported desktop changes: {states}")
            if changed:
                print("OBSERVED: document handler became foreground, outcome unknown, exactly one open, no replay")
            else:
                print("PASS: document handler opened copies once, foreground, pointer and clipboard unchanged")
        check(all(p.read_text(encoding="utf-8") == token + str(i) for i, p in enumerate(files)),
              "Source files changed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--include-open", action="store_true",
                        help="Also open documents through Launch Services. The test app may become active.")
    args = parser.parse_args()
    if sys.platform != "darwin":
        sys.exit("Requires macOS")
    build = ROOT / "target/file-fixture"
    build.mkdir(parents=True, exist_ok=True)
    bundle = build / "FileDelivery.app"
    executable = bundle / "Contents/MacOS/FileDelivery"
    executable.parent.mkdir(exist_ok=True, parents=True)
    (bundle / "Contents/Info.plist").write_bytes(plistlib.dumps({
        "CFBundleIdentifier": "com.alice.computer.test.filedelivery",
        "CFBundleExecutable": "FileDelivery", "CFBundlePackageType": "APPL", "LSUIElement": True,
        "CFBundleDocumentTypes": [{"CFBundleTypeName": "Test file", "CFBundleTypeRole": "Viewer",
                                   "LSItemContentTypes": ["public.plain-text"]}],
    }))
    package = ROOT / "macos-native-helper/.build/release"
    subprocess.run(["swiftc", "-module-cache-path", build / "modules", "-I", package / "Modules",
                    ROOT / "scripts/macos-fixture/FileDelivery.swift",
                    *sorted((package / "AliceFileDrop.build").glob("*.swift.o")), "-o", executable], check=True)
    subprocess.run(["codesign", "--force", "--sign", "-", bundle], check=True)
    with tempfile.TemporaryDirectory(dir="/private/tmp") as tmp:
        exercise(executable, Path(tmp), args.include_open)
