"""Opt-in, idle macOS desktop test. Capture and act only on an inactive fixture window."""
from pathlib import Path
import select
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "sdk/python"))
from alice_computer import Computer, ToolError  # noqa: E402


def check(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def expect(fixture, event):
    ready, _, _ = select.select([fixture.stdout], [], [], 5)
    check(ready, "No response from AppKit")
    report = fixture.stdout.readline().strip()
    check(report == event + " safe=true", f"Expected {event}, fixture reported {report}")


def exercise(fixture):
    expect(fixture, "ready")
    with Computer(ROOT / "target/release/alice-computer-mcp", execution_mode="background_only") as driver:
        check(driver.health().data["input_monitor_available"], "Input monitoring unavailable")
        owned = [w for w in driver.observe().data["windows"] if w["process_id"] == fixture.pid]
        check(len(owned) == 1 and not owned[0]["active"], "Expected one inactive fixture window")
        window = owned[0]["id"]

        def controls():
            view = driver.observe(window_id=window, semantic=True, compact=True).data
            check(view["target_window"]["process_id"] == fixture.pid
                  and not view["target_window"]["active"] and fixture.poll() is None,
                  "Fixture ownership or foreground state changed")
            rows = view["semantic"]["elements"]
            menu, = [r for r in rows if r.get("name") == "Alice Menu" and r["role"] == "AXButton"]
            vertical, slider, ignoring = sorted((r for r in rows if r["role"] == "AXSlider"),
                                                key=lambda r: r["bounds"]["point"]["y"])
            horizontal_bar, vertical_bar = sorted((r for r in rows if r["role"] == "AXScrollBar"),
                                                  key=lambda r: -r["bounds"]["extent"]["width"])
            return menu, slider, ignoring, vertical, horizontal_bar, vertical_bar, rows

        menu, slider, ignoring, vertical, horizontal_bar, vertical_bar, rows = controls()
        check(slider["range_value"] == ignoring["range_value"] == vertical["range_value"] == 25,
              "Unexpected initial state")
        check(horizontal_bar["range_value"] == vertical_bar["range_value"] == 0.25,
              "Unexpected initial scroll position")

        def send(control, end=None, *, start_fraction=0.25, end_fraction=0.75, expected=None):
            image = driver.screenshot(window_id=window)
            meta = image.data["metadata"]
            check(image.capture_id and meta["capture_scope"] == "window"
                  and meta["capture_window_id"] == window, "Unbound window frame")

            def point(row, fraction):
                box = row["bounds"]
                origin = meta["desktop_origin"]
                scale = meta["pixel_to_desktop_scale"]
                vertical_axis = box["extent"]["height"] > box["extent"]["width"]
                x, y = (0.5, fraction) if vertical_axis else (fraction, 0.5)
                return [(box["point"][axis] - origin[axis] + box["extent"][dimension] * ratio)
                        * scale[axis] for axis, dimension, ratio in
                        [("x", "width", x), ("y", "height", y)]]

            if end is None:
                x, y = point(control, 0.5)
                action = {"type": "click", "button": "right", "x": x, "y": y}
            else:
                action = {"type": "drag", "path": [point(control, start_fraction), point(end, end_fraction)]}
            check(fixture.poll() is None, "Fixture exited")
            try:
                reply = driver.act([action], window_id=window, capture_id=image.capture_id,
                                   include_screenshot=False, include_action_details=True)
            except ToolError as error:
                code = "BACKGROUND_UNAVAILABLE" if expected == "unsupported" else "ACTION_FAILED"
                if not expected or error.code != code:
                    raise
                result, = error.actions
                check(result["outcome"] == expected and not result["fallback_used"],
                      "Unexpected dispatch outcome or fallback")
                check(error.outcome_unknown == (expected == "outcome_unknown"),
                      "Incorrect dispatch certainty")
                return
            check(expected is None, "Unexpected gesture success")
            result, = reply.data["actions"]
            check(result["outcome"] == "performed" and not result["fallback_used"],
                  "Gesture did not complete in background")
            return result["result"]["verification"]

        send(slider, expected="unsupported")
        send(slider, ignoring, expected="unsupported")
        menu_result = send(menu)
        check("route=background_ax_show_menu" in menu_result["detail"] and not menu_result["verified"],
              "Unexpected menu dispatch or verification")
        expect(fixture, "menu")

        send(ignoring, ignoring, expected="outcome_unknown")
        expect(fixture, "ignored")
        confirmed = send(slider, slider)
        check("route=background_ax_slider_drag" in confirmed["detail"]
              and confirmed["verified"] and confirmed["range_value"] == 75,
              "Slider readback mismatch")
        expect(fixture, "slider 75.0")
        confirmed = send(vertical, vertical, start_fraction=0.75, end_fraction=0.25)
        check(confirmed["verified"] and confirmed["range_value"] == 75,
              "Vertical slider direction or value incorrect")
        expect(fixture, "vertical 75.0")
        send(vertical, vertical, start_fraction=0.75, end_fraction=0.25, expected="stale_element")

        def scroll(bar, dimension, event, *, reverse=False):
            children = [r for r in rows if r.get("parent_id") == bar["id"]]
            thumb, = [r for r in children if r["role"] == "AXValueIndicator"]
            subrole = "AXDecrementPage" if reverse else "AXIncrementPage"
            track, = [r for r in children if r["control_type"] == subrole]
            axis = "x" if dimension == "width" else "y"
            # Drag the thumb by two thirds of its remaining travel in either direction.
            origin = thumb["bounds"]["point"][axis] + thumb["bounds"]["extent"][dimension] / 2
            travel = track["bounds"]["extent"][dimension]
            delta = travel * (-2 if reverse else 2) / 3
            release = (origin + delta - track["bounds"]["point"][axis]) / travel
            report = send(thumb, track, start_fraction=0.5, end_fraction=release)
            target = 0.25 if reverse else 0.75
            check("route=background_ax_scrollbar_drag" in report["detail"]
                  and report["verified"] and abs(report["range_value"] - target) < 1e-6,
                  "Scroll bar direction or value incorrect")
            expect(fixture, event)
            if not reverse:
                send(thumb, track, start_fraction=0.5, end_fraction=release, expected="stale_element")

        scroll(horizontal_bar, "width", "scroll 540.0 180.0")
        scroll(vertical_bar, "height", "scroll 540.0 540.0")
        _, slider, ignoring, vertical, horizontal_bar, vertical_bar, rows = controls()
        check(slider["range_value"] == vertical["range_value"] == 75 and ignoring["range_value"] == 25,
              "Wrong control changed")
        check(all(abs(bar["range_value"] - 0.75) < 1e-6 for bar in (horizontal_bar, vertical_bar)),
              "Scroll positions did not persist")
        scroll(horizontal_bar, "width", "scroll 180.0 540.0", reverse=True)
        scroll(vertical_bar, "height", "scroll 180.0 180.0", reverse=True)
        print("PASS: AXShowMenu callback, horizontal and vertical sliders and scroll bars, "
              "stale and cross-control refusal, "
              "ignored write reported unknown without replay, foreground and pointer unchanged")


def main():
    if sys.platform != "darwin":
        sys.exit("This test requires an interactive, idle macOS desktop.")
    build = ROOT / "target/gesture-fixture"
    build.mkdir(parents=True, exist_ok=True)
    executable = build / "Gestures"
    subprocess.run(["swiftc", "-O", "-module-cache-path", build / "modules",
                    ROOT / "scripts/macos-fixture/Gestures.swift", "-o", executable], check=True)
    with subprocess.Popen([executable], stdout=subprocess.PIPE, text=True) as fixture:
        try:
            exercise(fixture)
        finally:
            if fixture.poll() is None:
                fixture.terminate()


if __name__ == "__main__":
    main()
