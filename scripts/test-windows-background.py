"""Windows-only opt-in tests. Use --run on an idle, unlocked desktop.
Use --concurrency separately for the physical keyboard and wheel check.
No synthetic input, existing application controls or display screenshots.
"""
import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import queue
import secrets
import subprocess
import sys
import tempfile
import threading
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "sdk/python"))
from alice_computer import Computer, ToolError  # noqa: E402

TEST = "tests::background_input::windows_hardware_during_background_invoke"
CARGO_TEST = ["cargo", "test", "--locked", "-p", "alice-computer-use-broker",
              "--features", "interactive-e2e", "--lib"]


def check(value, reason):
    if not value:
        raise RuntimeError(reason)


class Fixture:
    def __init__(self, binary, *args):
        self.process = subprocess.Popen([binary, *args], stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE, text=True, encoding="utf-8")
        self.events = queue.Queue()
        self.thread = threading.Thread(target=self.read, daemon=True)
        self.thread.start()

    def read(self):
        for line in self.process.stdout:
            self.events.put(json.loads(line))
        self.events.put({"event": "exit"})

    def send(self, command):
        print(command, file=self.process.stdin, flush=True)

    def expect(self, name, timeout=5):
        try:
            data = self.events.get(timeout=timeout)
        except queue.Empty:
            raise RuntimeError(f"Timed out waiting for {name}") from None
        check(data["event"] == name, f"Expected {name}, received {data['event']}")
        return data

    def counts(self):
        self.send("counts")
        event = self.expect("counts")
        check(not event["unsafe"], "Fixture lost foreground isolation")
        return event


@contextmanager
def fixture(binary, *args):
    child = Fixture(binary, *args)
    try:
        child.ready = child.expect("ready")
        yield child
    finally:
        if child.process.poll() is None:
            child.process.terminate()
        child.process.wait(timeout=5)
        child.thread.join(timeout=2)
        child.process.stdin.close()
        child.process.stdout.close()


def desktop():
    user = ctypes.windll.user32
    user.GetForegroundWindow.restype = wintypes.HWND
    point = wintypes.POINT()
    check(user.GetPhysicalCursorPos(ctypes.byref(point)), "Physical cursor position unavailable")
    foreground = user.GetForegroundWindow()
    check(foreground, "An unlocked interactive desktop is required")
    clipboard = user.GetClipboardSequenceNumber()
    check(clipboard, "Clipboard sequence unavailable")
    return foreground, point.x, point.y, clipboard


def refused(code, operation, **kwargs):
    try:
        operation(**kwargs)
    except ToolError as error:
        check(error.code == code and not error.retryable
              and error.outcome_unknown == (code == "FILE_DELIVERY_UNKNOWN"),
              f"Expected {code}, received {error.code}")
        return
    raise RuntimeError(f"Expected refusal {code}")


def idle(binary, sidecar, mcp):
    initial = desktop()
    pipe = "test_" + secrets.token_hex(12)
    with tempfile.TemporaryDirectory() as temp, fixture(binary, "back", pipe, sidecar) as back, \
            fixture(binary, "cover") as cover:
        root = Path(temp) / "approved"
        root.mkdir()
        files = [root / "原稿.txt", root / "second.txt"]
        for i, path in enumerate(files):
            path.write_text(f"alice{i}", encoding="utf-8")
        rejected = root / "refuse.txt"
        rejected.write_text("refuse")
        outside = root.parent / "outside.txt"
        outside.write_text("private")
        grants = dict(ALICE_COMPUTER_DESKTOP_FILE_ROOT=str(root),
                      ALICE_COMPUTER_DESKTOP_DROP_PIPE=pipe,
                      ALICE_COMPUTER_DESKTOP_OPEN_APP=str(binary))
        with patch.dict(os.environ, grants), Computer(mcp, sidecar, execution_mode="background_only") as driver:
            health = driver.health().data
            for capability in ("background_only_supported", "input_monitor_available", "window_capture_supported"):
                check(health.get(capability), f"Required capability unavailable: {capability}")
            windows = driver.observe().data["windows"]

            def owned(app):
                row, = [w for w in windows if w["process_id"] == app.process.pid]
                check(not row["active"] and app.process.poll() is None, "Expected inactive fixture")
                return row

            target, top = owned(back), owned(cover)
            check(windows.index(top) < windows.index(target)
                  and top["bounds"]["point"] == target["bounds"]["point"]
                  and top["bounds"]["extent"] == target["bounds"]["extent"], "Expected overlapping windows")
            window_id = target["id"]

            def capture(app, row, color):
                image = driver.screenshot(window_id=row["id"])
                meta = image.data["metadata"]
                check(image.capture_id and meta["capture_scope"] == "window"
                      and meta["capture_window_id"] == row["id"]
                      and meta["desktop_origin"] == row["bounds"]["point"]
                      and meta["pixel_to_desktop_scale"] == {"x": 1, "y": 1}, "Invalid window frame")
                rgb = json.loads(subprocess.check_output([binary, "sample", *map(str, app.ready["sample"])],
                                                         input=image.png, timeout=5))
                check(len(rgb) == 3 and all(abs(a-b) < 8 for a, b in zip(rgb, color)),
                      f"Unexpected fixture pixels {rgb}")
                return image.capture_id

            capture(cover, top, (20, 50, 138))
            old = capture(back, target, (239, 239, 239))
            x, y = back.ready["button"]
            back.send("move")
            back.expect("moved")
            refused("STALE_CAPTURE", driver.click, capture_id=old, x=x, y=y)
            check(back.counts()["button"] == 0, "Stale action dispatched")
            image = driver.screenshot(window_id=window_id)
            move = driver.act([{"type": "move", "x": x, "y": y}], capture_id=image.capture_id)
            check(move.data["screenshot"]["capture_window_id"] == window_id, "Unscoped follow-up")
            marker = json.loads(subprocess.check_output([binary, "sample", str(x), str(y)],
                                                        input=move.png, timeout=5))
            check(marker == [255, 80, 25], "Missing virtual cursor in follow-up image")
            result = driver.click(x, y, capture_id=move.capture_id)
            check(not result.data["actions"][0]["fallback_used"], "Unexpected pixel fallback")
            check(back.expect("button")["count"] == 1, "Expected one button invocation")
            check(desktop() == initial, "Window capture or UIA action changed the desktop")
            print("PASS: two overlapping windows, stale frame refusal and isolated UIA click")

            def element(kind):
                tree = driver.observe(window_id=window_id, semantic=True).data["semantic"]
                row, = [e for e in tree["elements"] if e["control_type"] == kind
                        and (kind != "button" or e.get("name") == "Alice Invoke")]
                return row

            def action(kind, operation, **extra):
                intent = dict(operation=operation, element_id=element(kind)["id"], **extra)
                data = driver.execute(intent, strategy="semantic_only").data
                check(data["final_outcome"] == "performed" and not data["fallback_used"]
                      and len(data["attempts"]) == 1, f"Expected one strict {operation}")
                check(desktop() == initial, f"Desktop changed after {operation}")

            refused("BACKGROUND_UNAVAILABLE", driver.execute,
                    intent={"operation": "focus", "element_id": element("edit")["id"]})
            refused("BACKGROUND_UNAVAILABLE", driver.act, window_id=window_id,
                    actions=[{"type": "type", "text": "blocked"}])
            action("edit", "set_value", value="后台 Alice")
            check(element("edit")["value_summary"] == "后台 Alice", "Wrong edit value")
            action("check_box", "toggle")
            check(element("check_box")["toggle_state"] is True, "Toggle did not change")
            action("slider", "set_range_value", value=60)
            check(element("slider")["range_value"] == 60, "Range write did not persist")
            action("button", "invoke")
            check(back.expect("button")["count"] == 2, "Invoke callback count mismatch")
            lx, ly = back.ready["list"]
            check(back.counts()["top"] == 0, "Expected the first list item at the top")
            frame = driver.screenshot(window_id=window_id)
            driver.act([{"type": "scroll", "x": lx, "y": ly, "scroll_x": 0, "scroll_y": 120}],
                       capture_id=frame.capture_id)
            check(back.counts()["top"] > 0 and desktop() == initial, "Background scroll failed")
            print("PASS: edit, toggle, range, invoke and scroll. Focus and raw typing rejected")

            dx, dy = back.ready["drop"]
            args = dict(window_id=window_id, x=dx, y=dy)
            refused("ACCESS_DENIED", driver.drop_files, files=[outside], **args)
            refused("BACKGROUND_UNAVAILABLE", driver.drop_files, window_id=top["id"], x=dx, y=dy, files=files)
            refused("BACKGROUND_UNAVAILABLE", driver.drop_files, window_id=window_id, x=x, y=y, files=files)
            check(back.counts()["files"] == 0, "Rejected delivery reached a handler")
            dropped = driver.drop_files(files=files, **args)
            check(dropped.data["verification"]["verified"] and back.expect("drop")["count"] == 1,
                  "Drop unconfirmed")
            opened = driver.open_files(window_id=window_id, files=files)
            check(not opened.data["verification"]["verified"] and back.expect("open")["count"] == 2,
                  "Open dispatch must not certify import")
            refused("FILE_DELIVERY_UNKNOWN", driver.drop_files, files=[rejected], **args)
            check(back.expect("refused")["count"] == 3, "Refusal callback missing")
            counts = back.counts()
            check(counts["button"] == 2 and counts["files"] == 3, "Duplicate dispatch")
            check(desktop() == initial and not cover.counts()["unsafe"], "Desktop changed")
        check(all(p.read_text(encoding="utf-8") == f"alice{i}" for i, p in enumerate(files)),
              "Original files changed")
        print("PASS: Unicode files, PID, point and grant checks, no replay, matching desktop samples")


def concurrency(binary, sidecar, harness):
    if harness is None:
        subprocess.run([*CARGO_TEST, "--no-run"], cwd=ROOT, check=True)
    command = [harness, TEST, "--exact", "--ignored", "--nocapture"] if harness else [
        *CARGO_TEST, TEST, "--", "--exact", "--ignored", "--nocapture"]
    with fixture(binary, "back", "-", "-", "slow") as back:
        # Do not close the user's input window while they are still typing.
        front = Fixture(binary, "front")
        try:
            front.expect("ready")
            print("Click the blue area and tap A while scrolling in it until the end message.", flush=True)
            front.expect("selected", timeout=90)
            env = dict(os.environ, ALICE_FIXTURE_FRONT=str(front.process.pid),
                       ALICE_FIXTURE_BACK=str(back.process.pid), ALICE_FIXTURE_SIDECAR=str(sidecar),
                       ALICE_FIXTURE_BUTTON="Alice Invoke")
            subprocess.run(command, cwd=ROOT, env=env, check=True, timeout=60)
            for i in range(32):
                check(back.expect("button")["count"] == i+1, "Expected one callback per action")
            check(back.counts()["button"] == 32, "Unexpected button count")
            counts = front.counts()
            check(counts["keys"] > 0 and counts["wheel"] > 0, "Both keyboard and wheel input are required")
        finally:
            if front.process.poll() is None:
                front.send("finish")
                front.expect("finished")
        print("PASS: 32 background callbacks during physical keyboard and wheel input")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--run", action="store_true", help="Test owned inactive windows. Keep the desktop idle")
    mode.add_argument("--concurrency", action="store_true", help="Manual keyboard and mouse wheel test")
    parser.add_argument("--bin-dir", type=Path, help="Use already-built binaries and test fixture from this directory")
    args = parser.parse_args()
    if sys.platform != "win32":
        parser.error("An interactive Windows desktop is required")
    if args.bin_dir:
        directory = args.bin_dir.resolve()
        binary = directory / "windows_background_fixture.exe"
        harness = directory / "windows_background_test.exe"
    else:
        subprocess.run(["cargo", "build", "--locked", "--release", "-p", "alice-computer",
                        "-p", "alice-computer-mcp"], cwd=ROOT, check=True)
        subprocess.run(["cargo", "build", "--locked", "--release", "-p", "alice-computer-use-runtime",
                        "--features", "interactive-e2e", "--example", "windows_background_fixture"],
                       cwd=ROOT, check=True)
        directory = ROOT / "target/release"
        binary = directory / "examples/windows_background_fixture.exe"
        harness = None
    sidecar = directory / "alice-computer.exe"
    if args.concurrency:
        concurrency(binary, sidecar, harness)
    else:
        idle(binary, sidecar, directory / "alice-computer-mcp.exe")


if __name__ == "__main__":
    main()
