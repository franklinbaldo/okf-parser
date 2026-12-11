#!/usr/bin/env -S uv run --script
#
# /// script
# requires-python = ">=3.12"
# dependencies = [
# ]
# ///
"""Run a command, measure wall time, and persist build metadata.

Designed for Cargo commands with `--timings`, but intentionally generic so it
can also measure supporting build steps. The JSON report is written even when
the command fails, and the wrapped command's exit code is preserved.
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import re
import shlex
import subprocess
import sys
import time
from collections import defaultdict
from pathlib import Path
from typing import Any


def _git_head() -> str | None:
    try:
        return subprocess.check_output(
            ["git", "rev-parse", "HEAD"],
            text=True,
            stderr=subprocess.DEVNULL,
        ).strip()
    except (OSError, subprocess.CalledProcessError):
        return None


def _command_version(command: str) -> str | None:
    try:
        return subprocess.check_output(
            [command, "--version"],
            text=True,
            stderr=subprocess.DEVNULL,
        ).strip()
    except (OSError, subprocess.CalledProcessError):
        return None


def _snapshot_timings(timings_dir: Path) -> dict[Path, tuple[int, int, int, int]]:
    if not timings_dir.is_dir():
        return {}
    snapshot: dict[Path, tuple[int, int, int, int]] = {}
    for path in timings_dir.glob("*"):
        if not path.is_file():
            continue
        stat = path.stat()
        snapshot[path] = (stat.st_mtime_ns, stat.st_ctime_ns, stat.st_ino, stat.st_size)
    return snapshot


def _cargo_summary(timing: Path) -> dict[str, Any] | None:
    if not timing.exists():
        return None
    source = timing.read_text(errors="replace")
    match = re.search(r"const UNIT_DATA = (\[.*?\n\]);", source, re.DOTALL)
    if match is None:
        return None
    units = json.loads(match.group(1))
    by_crate: defaultdict[str, float] = defaultdict(float)
    for unit in units:
        by_crate[unit["name"]] += float(unit.get("duration") or 0)
    top_crates = [
        {"crate": name, "compile_seconds": round(duration, 3)}
        for name, duration in sorted(by_crate.items(), key=lambda item: item[1], reverse=True)[:15]
    ]
    duration = re.search(r"^DURATION = ([0-9.]+);$", source, re.MULTILINE)
    return {
        "cargo_duration_seconds": float(duration.group(1)) if duration else None,
        "unit_count": len(units),
        "aggregate_unit_seconds": round(sum(by_crate.values()), 3),
        "top_crates": top_crates,
    }


def main(argv: list[str] | None = None) -> int:
    """Measure one command and persist reproducible build metadata."""
    parser = argparse.ArgumentParser()
    parser.add_argument("--label", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)

    command = args.command
    if command and command[0] == "--":
        command = command[1:]
    if not command:
        parser.error("a command is required after --")

    target_dir = Path(os.environ.get("CARGO_TARGET_DIR", "target"))
    timings_dir = target_dir / "cargo-timings"
    before = _snapshot_timings(timings_dir)

    started = time.time()
    monotonic_started = time.monotonic()
    try:
        completed = subprocess.run(command, check=False)
        returncode = completed.returncode
    except OSError as exc:
        sys.stderr.write(f"failed to start {command[0]!r}: {exc}\n")
        returncode = 127
    elapsed = time.monotonic() - monotonic_started

    after = _snapshot_timings(timings_dir)
    produced = sorted(path for path, meta in after.items() if before.get(path) != meta)
    timing_files = [str(path) for path in produced]
    timing_html = timings_dir / "cargo-timing.html"
    cargo_summary = _cargo_summary(timing_html) if timing_html in produced else None
    cargo_timing_status = "captured" if cargo_summary is not None else "not_produced"

    report: dict[str, Any] = {
        "schema_version": 2,
        "label": args.label,
        "command": command,
        "command_shell": shlex.join(command),
        "returncode": returncode,
        "elapsed_seconds": round(elapsed, 3),
        "started_unix": round(started, 3),
        "git_head": _git_head(),
        "platform": platform.platform(),
        "machine": platform.machine(),
        "python": platform.python_version(),
        "tool_version": _command_version(command[0]),
        "cargo_target_dir": str(target_dir),
        "cargo_timing_status": cargo_timing_status,
        "cargo_timing_files": timing_files,
        "cargo_summary": cargo_summary,
        "github_runner": {
            "os": os.environ.get("RUNNER_OS"),
            "arch": os.environ.get("RUNNER_ARCH"),
            "name": os.environ.get("RUNNER_NAME"),
        },
    }

    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")

    sys.stdout.write(
        f"[build-timing] {args.label}: {elapsed:.3f}s (exit {returncode}); report={args.output}\n"
    )
    if cargo_summary is not None:
        for item in cargo_summary["top_crates"][:5]:
            sys.stdout.write(
                f"[build-timing] crate {item['crate']}: {item['compile_seconds']:.3f}s aggregate\n"
            )
    return returncode


if __name__ == "__main__":
    raise SystemExit(main())
