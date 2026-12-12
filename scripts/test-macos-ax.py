"""Opt-in background AX test. Uses only two same-title, fixture-owned windows."""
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


def receive(fixture):
    ready, _, _ = select.select([fixture.stdout], [], [], 5)
    check(ready, "No response from the AppKit fixture")
    return fixture.stdout.readline().strip()


def exercise(fixture):
    check(receive(fixture) == "ready", "The AppKit fixture failed to start")
    with Computer(ROOT / "target/release/alice-computer-mcp", execution_mode="background_only") as driver:
        health = driver.health().data
        check(health["input_monitor_available"], "Input monitoring is unavailable")
        windows = driver.observe().data["windows"]
        owned = sorted((w for w in windows if w["process_id"] == fixture.pid),
                       key=lambda w: w["bounds"]["point"]["x"])
        check(len(owned) == 2 and not any(w["active"] for w in owned),
              "Expected two background windows owned by the fixture")
        left, right = (w["id"] for w in owned)

        def button(window_id, name):
            view = driver.observe(
                window_id=window_id, semantic=True, compact=True,
                query={"role": "AXButton", "text": name, "actionable_only": True},
                wait_ms=1000,
            ).data
            rows = view["semantic"]["elements"]
            check(view["target_window"]["process_id"] == fixture.pid and fixture.poll() is None,
                  "Fixture exited or window no longer belongs to it")
            check(not view["target_window"]["active"], "Fixture became active")
            check(len(rows) == 1 and rows[0]["name"] == name, "Unexpected control in fixture")
            return rows[0]["id"]

        old = button(left, "Alice Left")
        current = button(right, "Alice Right")
        for window, element, expected in [
            (right, current, None), (left, current, "WINDOW_MISMATCH"), (left, old, "STALE_ELEMENT")
        ]:
            try:
                driver.validate(window_id=window, element_id=element)
            except ToolError as error:
                if expected is None or error.code != expected:
                    raise
            else:
                check(expected is None, "Incorrectly validated an unrelated or stale ID")

        # No pixel fallback, no global input. Confirm the callback independently.
        check(fixture.poll() is None, "Fixture exited before dispatch")
        result = driver.execute({"operation": "invoke", "element_id": current}, strategy="semantic_only")
        check(result.data["final_outcome"] == "performed" and not result.data["fallback_used"],
              "AX invoke did not complete through the semantic backend")
        status = receive(fixture)
        check(status == "pressed 1 background=true cursor=true", "Fixture reported " + status)
        button(right, "Alice Updated")
        button(left, "Alice Left")
        print("PASS: two same-title windows, scoped IDs, stale rejection, one AX invocation, "
              "foreground and cursor unchanged, both window states verified")


def main():
    if sys.platform != "darwin":
        sys.exit("This test requires macOS with an interactive, idle desktop.")
    build = ROOT / "target/ax-fixture"
    build.mkdir(parents=True, exist_ok=True)
    executable = build / "Fixture"
    subprocess.run(["swiftc", "-module-cache-path", build / "modules",
                    ROOT / "scripts/macos-fixture/Fixture.swift", "-o", executable], check=True)
    with subprocess.Popen([executable], stdout=subprocess.PIPE, text=True) as fixture:
        try:
            exercise(fixture)
        finally:
            if fixture.poll() is None:
                fixture.terminate()


if __name__ == "__main__":
    main()
