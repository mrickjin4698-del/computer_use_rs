"""Opt-in window-only acceptance on an idle macOS desktop. No global input."""
from pathlib import Path
import select
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "sdk/python"))
from alice_computer import Computer, ToolError  # noqa: E402


def check(ok, message):
    if not ok:
        raise RuntimeError(message)


def expect(fixture, event):
    ready, _, _ = select.select([fixture.stdout], [], [], 5)
    check(ready, "Missing fixture response")
    status = fixture.stdout.readline().strip()
    check(status == event + " safe=true", "Unexpected fixture response " + status)


def exercise(fixture, executable):
    expect(fixture, "ready")
    with Computer(ROOT / "target/release/alice-computer-mcp", execution_mode="background_only") as driver:
        health = driver.health().data
        check(health.get("window_capture_supported"), "Sidecar lacks window capture")
        def pair():
            owned = [w for w in driver.observe().data["windows"] if w["process_id"] == fixture.pid]
            check(len(owned) == 2 and not any(w["active"] for w in owned), "Fixture must stay inactive")
            cover, target = owned  # CGWindowList is front to back.
            for axis, dimension in (("x", "width"), ("y", "height")):
                front, back = cover["bounds"], target["bounds"]
                check(front["point"][axis] < back["point"][axis]
                      and front["point"][axis] + front["extent"][dimension]
                      > back["point"][axis] + back["extent"][dimension], "Target is not fully covered")
            return cover, target

        def verify(image, window, color):
            meta = image.data.get("metadata") or image.data["screenshot"]
            check(meta["capture_scope"] == "window" and meta["capture_window_id"] == window["id"]
                  and image.capture_id and meta["desktop_origin"] == window["bounds"]["point"],
                  "Incorrect frame scope or origin")
            for axis, dimension in (("x", "width"), ("y", "height")):
                pixels = window["bounds"]["extent"][dimension] * meta["pixel_to_desktop_scale"][axis]
                check(abs(pixels - meta[dimension]) <= 0.5, "Image does not fit window bounds")
            sampled = subprocess.check_output([executable, "sample"], input=image.png, timeout=5)
            actual = sampled.decode().strip()
            check(actual == color, f"Expected {color} pixels, received {actual}")

        cover, target = pair()
        verify(driver.screenshot(window_id=cover["id"]), cover, "red")
        first = driver.screenshot(window_id=target["id"])
        verify(first, target, "green")
        print("PASS: separate red and green images for two fully overlapping inactive windows", flush=True)
        check(health["input_monitor_available"], "Input monitoring unavailable")
        print("move", file=fixture.stdin, flush=True)
        expect(fixture, "moved")
        deadline = time.monotonic() + 1.5
        while True:
            _, moved = pair()
            if moved["bounds"] != target["bounds"] or time.monotonic() >= deadline:
                break
            time.sleep(0.025)
        check(moved["id"] == target["id"] and moved["bounds"] != target["bounds"], "Move failed")
        try:
            driver.click(1, 1, capture_id=first.capture_id)
        except ToolError as error:
            check(error.code == "STALE_CAPTURE" and not error.actions, "Moved image was not rejected")
        else:
            raise RuntimeError("Moved image accepted")

        image = driver.observe(window_id=moved["id"], screenshot_scope="window", include_screenshot=True,
                               semantic=True, query={"role": "AXButton", "text": "Under"}, wait_ms=500)
        verify(image, moved, "green")
        button, = image.data["semantic"]["elements"]
        frame = image.data["screenshot"]
        rect = button["bounds"]
        point = [(rect["point"][axis] + rect["extent"][dimension] / 2 - frame["desktop_origin"][axis])
                 * frame["pixel_to_desktop_scale"][axis] for axis, dimension in (("x", "width"), ("y", "height"))]
        check(fixture.poll() is None, "Fixture exited before dispatch")
        try:
            result = driver.act([{"type": "click", "x": point[0], "y": point[1]}],
                                window_id=moved["id"], capture_id=image.capture_id, include_action_details=True)
        except ToolError as error:
            details = [a.get("result", {}).get("explanation") for a in error.actions]
            raise RuntimeError(f"Fixture click refused ({error.code}) {details}") from error
        expect(fixture, "pressed 0")
        verify(result, moved, "green")
        check(result.capture_id != image.capture_id and result.data["coordinate_frame_id"] == frame["frame_id"]
              and not result.data["actions"][0]["fallback_used"], "Unbound pointer action")
        pair()
        print("PASS: stale coordinates refused, lower button pressed, follow-up image isolated, "
              "foreground and mouse unchanged")


def main():
    if sys.platform != "darwin":
        sys.exit("Requires macOS with an idle interactive desktop")
    build = ROOT / "target/window-fixture"
    build.mkdir(parents=True, exist_ok=True)
    executable = build / "WindowCapture"
    subprocess.run(["swiftc", "-module-cache-path", build / "modules",
                    ROOT / "scripts/macos-fixture/WindowCapture.swift", "-o", executable], check=True)
    with subprocess.Popen([executable], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as fixture:
        try:
            exercise(fixture, executable)
        finally:
            if fixture.poll() is None:
                fixture.terminate()


if __name__ == "__main__":
    main()
