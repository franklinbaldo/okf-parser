#!/usr/bin/env -S uv run --script
#
# /// script
# requires-python = ">=3.12"
# dependencies = [
# ]
# ///
"""Create a repeatable OKF corpus and benchmark native binaries."""

from __future__ import annotations

import argparse
import json
import shutil
import statistics
import subprocess
import tempfile
import time
from pathlib import Path


def prepare(root: Path, count: int) -> None:
    if count < 1:
        msg = "count must be at least 1"
        raise ValueError(msg)
    root.parent.mkdir(parents=True, exist_ok=True)
    staging = Path(tempfile.mkdtemp(prefix=f".{root.name}.tmp-", dir=root.parent))
    backup_holder: Path | None = None
    backup_path: Path | None = None
    rolled_back = True
    try:
        for index in range(count):
            path = staging / f"note-{index:04d}.md"
            path.write_text(
                "---\n"
                "type: Note\n"
                f"sequence: {index}\n"
                f"group: g{index % 20}\n"
                "---\n\n"
                f"# Note {index}\n\n"
                f"Retry budget observation {index}. "
                f"Shared token alpha-{index % 37} beta-{index % 13}.\n",
                encoding="utf-8",
            )
        if root.exists():
            backup_holder = Path(tempfile.mkdtemp(prefix=f".{root.name}.bak-", dir=root.parent))
            backup_path = backup_holder / root.name
            root.replace(backup_path)
            rolled_back = False
        staging.replace(root)
        rolled_back = True
    except Exception:
        if not rolled_back and backup_path is not None and backup_path.exists():
            try:
                backup_path.replace(root)
                rolled_back = True
            except OSError:
                pass
        raise
    finally:
        if staging.exists():
            shutil.rmtree(staging, ignore_errors=True)
        if backup_holder is not None and rolled_back:
            shutil.rmtree(backup_holder, ignore_errors=True)


def timed(command: list[str], repeats: int) -> dict[str, float]:
    subprocess.run(command, check=True, stdout=subprocess.DEVNULL)
    samples = []
    for _ in range(repeats):
        started = time.perf_counter()
        subprocess.run(command, check=True, stdout=subprocess.DEVNULL)
        samples.append(time.perf_counter() - started)
    return {
        "median_seconds": round(statistics.median(samples), 6),
        "min_seconds": round(min(samples), 6),
        "max_seconds": round(max(samples), 6),
    }


def _parse_binaries(
    raw_items: list[str], parser: argparse.ArgumentParser
) -> list[tuple[str, Path]]:
    parsed: list[tuple[str, Path]] = []
    seen_labels: set[str] = set()
    for item in raw_items:
        label, sep, raw_path = item.partition("=")
        if not sep or not label or not raw_path:
            parser.error(f"--binary must use label=path format, got {item!r}")
        if label in seen_labels:
            parser.error(f"duplicate --binary label {label!r}")
        binary = Path(raw_path)
        if not binary.is_file():
            parser.error(f"--binary path does not exist: {binary}")
        seen_labels.add(label)
        parsed.append((label, binary))
    return parsed


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--fixture", type=Path, required=True)
    parser.add_argument("--prepare", action="store_true")
    parser.add_argument("--count", type=int, default=1000)
    parser.add_argument("--binary", action="append", default=[])
    parser.add_argument("--repeats", type=int, default=5)
    parser.add_argument("--output", type=Path)
    args = parser.parse_args(argv)

    if args.count < 1:
        parser.error("--count must be at least 1")
    if args.repeats < 1:
        parser.error("--repeats must be at least 1")
    binaries = _parse_binaries(args.binary, parser)
    if binaries and args.output is None:
        parser.error("--output is required with --binary")

    if args.prepare:
        prepare(args.fixture, args.count)

    if not binaries:
        return 0

    results = {}
    for label, binary in binaries:
        commands = {
            "parse_inventory": [str(binary), "inventory", str(args.fixture)],
            "search": [
                str(binary),
                "search",
                str(args.fixture),
                "retry budget",
                "--limit",
                "20",
            ],
            "sql": [
                str(binary),
                "sql",
                str(args.fixture),
                "SELECT count(*) AS concepts FROM concepts",
            ],
        }
        results[label] = {
            "binary": str(binary),
            "size_bytes": binary.stat().st_size,
            "benchmarks": {
                name: timed(command, args.repeats) for name, command in commands.items()
            },
        }

    output: Path | None = args.output
    if output is None:
        parser.error("--output is required with --binary")
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(results, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
