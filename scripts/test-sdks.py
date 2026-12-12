"""Exercise both local SDKs against the Rust adapter and a synthetic sidecar."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]


def main():
    node = shutil.which("node")
    ts = ROOT / "sdk/typescript"
    tsc = ts / "node_modules/typescript/bin/tsc"
    if not node or not tsc.is_file():
        sys.exit("Install Node.js and run npm ci in sdk/typescript first.")
    build = subprocess.run(
        ["cargo", "test", "--locked", "-p", "alice-computer-mcp", "--test",
         "capture_stdio", "--no-run", "--message-format=json-render-diagnostics"],
        cwd=ROOT, check=True, stdout=subprocess.PIPE,
    )
    # Use Cargo's paths, including any custom target directory, profile
    # and platform suffix. Never select a stale binary by filesystem glob.
    binaries = {}
    for line in build.stdout.splitlines():
        event = json.loads(line)
        if event.get("executable"):
            binaries[event["target"]["name"]] = event["executable"]
    env = dict(
        os.environ,
        ALICE_MCP_PATH=binaries["alice-computer-mcp"],
        ALICE_FIXTURE_PATH=binaries["capture_stdio"],
        PYTHONPATH=str(ROOT / "sdk/python"),
    )
    subprocess.run(
        [sys.executable, "-m", "unittest", "discover", "-s", "sdk/python/tests", "-v"],
        cwd=ROOT, env=env, check=True,
    )
    if npm := shutil.which("npm"):
        subprocess.run([npm, "test"], cwd=ts, env=env, check=True)
    else:
        # A bundled Node runtime may have an installed workspace and no npm.
        subprocess.run([node, tsc, "-p", "tsconfig.json"], cwd=ts, env=env, check=True)
        subprocess.run([node, tsc, "--noEmit", "--strict", "--target", "ES2022",
                        "--module", "NodeNext", "test/types.ts"], cwd=ts, env=env, check=True)
        subprocess.run([node, "--test", "test/client.test.mjs"], cwd=ts, env=env, check=True)


if __name__ == "__main__":
    main()
