"""Manual macOS acceptance. Run python3 scripts/test-macos-concurrency.py --run.

Requires an already authorized terminal and sidecar (Input Monitoring and
Accessibility). Select only the blue test window. Tap harmless keys and scroll
or click inside it until the end message, then stop and close the window.
"""
from contextlib import ExitStack
from pathlib import Path
import argparse
import os
import secrets
import select
import subprocess
import sys
import threading

ROOT = Path(__file__).resolve().parents[1]
TEST = "tests::background_input::hardware_during_background_invoke"


def run():
    build = ROOT / "target/concurrency-fixture"
    build.mkdir(parents=True, exist_ok=True)
    helper = build / "Concurrency"
    subprocess.run(["swiftc", "-module-cache-path", build / "modules",
                    ROOT / "scripts/macos-fixture/Concurrency.swift", "-o", helper], check=True)
    if subprocess.run([helper, "preflight"]).returncode:
        sys.exit("Requires existing Accessibility and Input Monitoring grants")
    subprocess.run(["cargo", "build", "--locked", "-p", "alice-computer"], cwd=ROOT, check=True)
    cargo = ["cargo", "test", "--locked", "--lib", "-p", "alice-computer-use-broker",
             "--features", "interactive-e2e"]
    subprocess.run([*cargo, "--no-run"], cwd=ROOT, check=True)

    with ExitStack() as stack:
        def fixture(*args):
            process = stack.enter_context(subprocess.Popen(
                [helper, *args], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True))
            stack.callback(lambda: process.terminate() if process.poll() is None else None)
            return process

        token = "Alice-" + secrets.token_hex(8)
        # Leave the input area open after either outcome. Closing the pipe
        # also tells it to stop safely if the test process exits early.
        front = subprocess.Popen([helper, "front"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                 stderr=subprocess.DEVNULL, text=True)
        stack.callback(front.stdin.close)
        back = fixture("back", str(front.pid), token)
        env = dict(os.environ, ALICE_FIXTURE_FRONT=str(front.pid), ALICE_FIXTURE_BACK=str(back.pid),
                   ALICE_FIXTURE_BUTTON=token, ALICE_FIXTURE_SIDECAR=str(ROOT / "target/debug/alice-computer"))
        print("点击蓝色区域准备测试。看到「测试中」再轻按 A 并在蓝窗内点击或滚动。", flush=True)
        if not select.select([front.stdout], [], [], 90)[0] or front.stdout.readline().strip() != "selected":
            raise RuntimeError("No foreground fixture selected. Live broker test did not run.")
        print("run", file=front.stdin, flush=True)
        with subprocess.Popen([*cargo, TEST, "--", "--exact", "--ignored", "--nocapture"],
                              stdout=subprocess.PIPE, text=True, env=env, cwd=ROOT) as test:
            def report_progress():
                for line in test.stdout:
                    print(line, end="", flush=True)
                    if line.startswith("progress "):
                        print(line, file=front.stdin, end="", flush=True)

            progress = threading.Thread(target=report_progress)
            progress.start()
            try:
                status = test.wait(timeout=30)
            finally:
                if test.poll() is None:
                    test.kill()
                progress.join(timeout=2)
            if status:
                sys.exit("No live concurrency confirmation. See event counts above.")
        # Keep the foreground fixture active through the final AX confirmation.
        output, _ = back.communicate("finish\n", timeout=3)
        if back.returncode or output.strip() != "ok 12":
            raise RuntimeError("Could not confirm fixture activation or callback count")
        print("finish", file=front.stdin, flush=True)
        if not select.select([front.stdout], [], [], 3)[0] or front.stdout.readline().strip() != "ok 0":
            raise RuntimeError("Foreground fixture lost activation")
    print("PASS: twelve confirmed background AX invocations, with foreground keyboard and pointer activity")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--run", action="store_true", help="Start the interactive test")
    args = parser.parse_args()
    if not args.run:
        parser.print_help()
    elif sys.platform != "darwin":
        sys.exit("Requires a previously authorized interactive macOS desktop")
    else:
        run()
