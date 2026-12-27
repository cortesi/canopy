#!/usr/bin/env python3
"""Compare saved builds of the Canopy frame cost tests on macOS or Linux.

Requires Python 3.9+ with only the standard library. From the repository
root, save a build on each revision in the same checkout, then compare.

    python3 crates/canopy-widgets/benches/frame_cost.py build tmp/base
    python3 crates/canopy-widgets/benches/frame_cost.py build tmp/candidate
    python3 crates/canopy-widgets/benches/frame_cost.py run tmp/base tmp/candidate

Run with one directory for a baseline alone. The test profile is unoptimized.
CPU covers the action, turn and encoding. RSS covers the whole test process.
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import sys
import tempfile


def build(directory):
    """Save the test before a later Cargo build can replace it."""
    env = {
        key: value
        for key, value in os.environ.items()
        if not key.startswith("CARGO_PKG_")
        and key not in ("CARGO_MANIFEST_DIR", "CARGO_MANIFEST_PATH", "CARGO_MANIFEST_LINKS")
    }
    output = subprocess.check_output(
        [
            "cargo", "test", "--locked", "--no-run", "--all-features",
            "-p", "canopy-widgets", "--test", "frame_cost",
            "--message-format=json-render-diagnostics",
        ],
        env=env, text=True,
    )
    (exe,) = (
        message["executable"]
        for message in map(json.loads, output.splitlines())
        if message["reason"] == "compiler-artifact"
        and message["target"]["name"] == "frame_cost"
        and message["target"]["kind"] == ["test"]
        and message["executable"]
    )
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    if subprocess.check_output(["git", "status", "--porcelain"]):
        revision += "-dirty"
    directory.mkdir(parents=True, exist_ok=True)
    shutil.copy2(exe, directory / "frame_cost")
    (directory / "revision").write_text(revision + "\n")
    print(f"Saved {revision} in {directory}")


def trial(directory, case):
    """One fresh process gives each trial an independent peak RSS."""
    exe = str(directory / "frame_cost")
    with tempfile.TemporaryDirectory() as scratch:
        output = Path(scratch) / "samples.json"
        pid = os.posix_spawn(
            exe, [exe, "--exact", case, "--nocapture"],
            dict(os.environ, CANOPY_FRAME_COST_OUTPUT=str(output)),
            file_actions=[(os.POSIX_SPAWN_OPEN, 1, os.devnull, os.O_WRONLY, 0)],
        )
        _, status, usage = os.wait4(pid, 0)
        if status or not output.exists():
            raise SystemExit(f"{directory} {case} failed, status {status}")
        first, *samples = json.loads(output.read_text())
    if len(samples) != 60:
        raise SystemExit(f"Expected 60 measured updates, got {len(samples)}")
    return {
        "first": first,
        "update": aggregate(samples, statistics.mean),
        "max_bytes": max(sample["bytes"] for sample in samples),
        "max_commands": max(sample["commands"] for sample in samples),
        "peak_rss_bytes": usage.ru_maxrss * (1024 if sys.platform == "linux" else 1),
    }


def aggregate(rows, function):
    """Apply a summary statistic independently to each measured quantity."""
    return {key: function(row[key] for row in rows) for key in rows[0]}


def run(builds):
    """Alternate order across five trials, keeping new cases separate."""
    cases = {}
    report = {}
    for path in builds:
        listing = subprocess.check_output([path / "frame_cost", "--list"], text=True)
        cases[path] = {line.removesuffix(": test") for line in listing.splitlines() if line.endswith(": test")}
        if not cases[path]:
            raise SystemExit(f"No tests in {path}")
        report[str(path)] = {"revision": (path / "revision").read_text().strip()}
    for case in sorted(set.union(*cases.values())):
        trials = {path: [] for path in builds if case in cases[path]}
        order = list(trials)
        for _ in range(5):
            for path in order:
                trials[path].append(trial(path, case))
            order.reverse()
        for path, rows in trials.items():
            report[str(path)][case] = {
                "first": aggregate([r["first"] for r in rows], statistics.median),
                "update": aggregate([r["update"] for r in rows], statistics.median),
                "max_bytes": max(r["max_bytes"] for r in rows),
                "max_commands": max(r["max_commands"] for r in rows),
                "median_peak_rss_bytes": statistics.median(r["peak_rss_bytes"] for r in rows),
            }
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="action", required=True)
    commands.add_parser("build").add_argument("directory", type=Path)
    commands.add_parser("run").add_argument("builds", nargs="+", type=Path)
    args = parser.parse_args()
    if args.action == "build":
        build(args.directory)
    else:
        run(args.builds)
