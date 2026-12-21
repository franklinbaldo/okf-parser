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
import shutil
import subprocess
import sys
import time
from collections import defaultdict
from enum import StrEnum
from pathlib import Path
from typing import Any


class CargoTimingStatus(StrEnum):
    """Explicit capture state for Cargo's HTML timing report."""

    NOT_PRODUCED = "not_produced"
    CAPTURED = "captured"
    PARSE_FAILED = "parse_failed"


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


def _cargo_summary(timing: Path) -> tuple[dict[str, Any] | None, str | None]:
    try:
        source = timing.read_text(errors="replace")
        match = re.search(r"const UNIT_DATA = (\[.*?\n\]);", source, re.DOTALL)
        if match is None:
            return None, "missing UNIT_DATA block in cargo-timing.html"
        units = json.loads(match.group(1))
        if not isinstance(units, list):
            return None, "UNIT_DATA is not a JSON list"
        by_crate: defaultdict[str, float] = defaultdict(float)
        for unit in units:
            if not isinstance(unit, dict):
                return None, "UNIT_DATA entry is not an object"
            name = unit["name"]
            if not isinstance(name, str):
                return None, "UNIT_DATA entry name is not a string"
            by_crate[name] += float(unit.get("duration") or 0)
        top_crates = [
            {"crate": name, "compile_seconds": round(duration, 3)}
            for name, duration in sorted(by_crate.items(), key=lambda item: item[1], reverse=True)[
                :15
            ]
        ]
        duration = re.search(r"^DURATION = ([0-9.]+);$", source, re.MULTILINE)
        return (
            {
                "cargo_duration_seconds": float(duration.group(1)) if duration else None,
                "unit_count": len(units),
                "aggregate_unit_seconds": round(sum(by_crate.values()), 3),
                "top_crates": top_crates,
            },
            None,
        )
    except (OSError, json.JSONDecodeError, KeyError, TypeError, ValueError) as exc:
        return None, f"{type(exc).__name__}: {exc}"


def _copy_produced_timings(produced: list[Path], destination: Path) -> list[str]:
    destination.mkdir(parents=True, exist_ok=True)
    copied: list[str] = []
    for path in produced:
        target = destination / path.name
        shutil.copy2(path, target)
        copied.append(str(target))
    return copied


def main(argv: list[str] | None = None) -> int:
    """Measure one command and persist reproducible build metadata."""
    parser = argparse.ArgumentParser()
    parser.add_argument("--label", required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--copy-timings-to", type=Path, default=None)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args(argv)

    command = args.command
    if command and command[0] == "--":
        command = command[1:]
    if not command:
        parser.error("a command is required after --")

    target_dir = Path(os.environ.get("CARGO_TARGET_DIR") or "target")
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
    timing_html = timings_dir / "cargo-timing.html"
    cargo_summary: dict[str, Any] | None = None
    cargo_timing_error: str | None = None
    if timing_html not in produced:
        cargo_timing_status = CargoTimingStatus.NOT_PRODUCED
    else:
        cargo_summary, cargo_timing_error = _cargo_summary(timing_html)
        cargo_timing_status = (
            CargoTimingStatus.CAPTURED
            if cargo_summary is not None
            else CargoTimingStatus.PARSE_FAILED
        )

    if args.copy_timings_to is not None and produced:
        try:
            timing_files = _copy_produced_timings(produced, args.copy_timings_to)
        except OSError as exc:
            sys.stderr.write(f"failed to archive timing files: {exc}\n")
            timing_files = [str(path) for path in produced]
            if cargo_timing_error is None:
                cargo_timing_error = f"archive failed: {exc}"
    else:
        timing_files = [str(path) for path in produced]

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
        "cargo_timing_status": cargo_timing_status.value,
        "cargo_timing_error": cargo_timing_error,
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
