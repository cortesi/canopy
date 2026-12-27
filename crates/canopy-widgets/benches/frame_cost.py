#!/usr/bin/env python3
"""Compare saved builds of the Canopy frame cost tests on macOS or Linux.

Requires Python 3.9+ with only the standard library. From the repository
root, save a build on each revision in the same checkout, then compare.

    python3 crates/canopy-widgets/benches/frame_cost.py build tmp/base
    python3 crates/canopy-widgets/benches/frame_cost.py build tmp/candidate
    python3 crates/canopy-widgets/benches/frame_cost.py run tmp/base tmp/candidate
    python3 crates/canopy-widgets/benches/frame_cost.py storage tmp/candidate

Compare help_separate across revisions. The help_inline results appear
only for builds that also exercise the default inline title.

Storage peaks are sampled after the first paint and each of 66 updates,
including the six warmups. This separate pass includes the receiver.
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


def samples(directory, case, output_key):
    """One fresh process gives each trial an independent peak RSS."""
    exe = str(directory / "frame_cost")
    with tempfile.TemporaryDirectory() as scratch:
        output = Path(scratch) / "samples.json"
        env = os.environ.copy()
        env.pop("CANOPY_FRAME_COST_OUTPUT", None)
        env.pop("CANOPY_FRAME_STORAGE_OUTPUT", None)
        env[output_key] = str(output)
        pid = os.posix_spawn(
            exe, [exe, "--exact", case, "--nocapture"],
            env,
            file_actions=[(os.POSIX_SPAWN_OPEN, 1, os.devnull, os.O_WRONLY, 0)],
        )
        _, status, usage = os.wait4(pid, 0)
        if status:
            raise SystemExit(f"{directory} {case} failed, status {status}")
        if not output.exists():
            raise SystemExit(f"{directory} {case} did not report {output_key}. Rebuild to enable it.")
        return json.loads(output.read_text()), usage


def trial(directory, case):
    """Summarize the first paint separately from warmed updates."""
    records, usage = samples(directory, case, "CANOPY_FRAME_COST_OUTPUT")
    first, *updates = records
    if len(updates) != 60:
        raise SystemExit(f"Expected 60 measured updates, got {len(updates)}")
    return {
        "first": first,
        "update": aggregate(updates, statistics.mean),
        "max_bytes": max(sample["bytes"] for sample in updates),
        "max_commands": max(sample["commands"] for sample in updates),
        "peak_rss_bytes": usage.ru_maxrss * (1024 if sys.platform == "linux" else 1),
    }


def aggregate(rows, function):
    """Apply a summary statistic independently to each measured quantity."""
    return {key: function(row[key] for row in rows) for key in rows[0]}


def workloads(directory):
    """Enumerate the workloads supported by one saved executable."""
    listing = subprocess.check_output([directory / "frame_cost", "--list"], text=True)
    cases = {line.removesuffix(": test") for line in listing.splitlines() if line.endswith(": test")}
    if not cases:
        raise SystemExit(f"No tests in {directory}")
    return cases


def storage(directory):
    """Measure one uninterrupted receiver session per workload."""
    report = {"revision": (directory / "revision").read_text().strip()}
    for case in sorted(workloads(directory)):
        records, _ = samples(directory, case, "CANOPY_FRAME_STORAGE_OUTPUT")
        if len(records) != 67:
            raise SystemExit(f"Expected 67 received frames, got {len(records)}")
        report[case] = {
            "first": records[0],
            "peak_live_sets": max(r["live_sets"] for r in records),
            "peak_interned_sets": max(r["interned_sets"] for r in records),
        }
    print(json.dumps(report, indent=2))


def run(builds):
    """Alternate order across five trials, keeping new cases separate."""
    cases = {path: workloads(path) for path in builds}
    report = {str(path): {"revision": (path / "revision").read_text().strip()} for path in builds}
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
    commands.add_parser("storage").add_argument("directory", type=Path)
    commands.add_parser("run").add_argument("builds", nargs="+", type=Path)
    args = parser.parse_args()
    if args.action == "build":
        build(args.directory)
    elif args.action == "storage":
        storage(args.directory)
    else:
        run(args.builds)
