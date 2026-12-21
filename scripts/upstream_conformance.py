#!/usr/bin/env -S uv run --script
#
# /// script
# requires-python = ">=3.12"
# dependencies = [
# ]
# ///
"""Check the pinned upstream OKF revision against a local checkout of it.

Run this when bumping ``conformance/upstream/UPSTREAM.json`` to a new upstream
revision:

    git clone https://github.com/GoogleCloudPlatform/knowledge-catalog /tmp/kc
    uv run --script scripts/upstream_conformance.py /tmp/kc

It reports, without changing any file:

- whether the last commit that changed the specification is the pinned one and
  its digest matches;
- every registered clause whose quoted text no longer appears in the
  specification, which is the reviewable semantic diff of the bump;
- every example bundle upstream ships whose error codes differ from the pin
  (``examples`` records known divergences, such as ``acme_retail``'s OKF006).

The exit status is non-zero when any of those disagrees with the pin. Example
bundles are checked with this repository's own ``okf-parser check``.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path

_REPOSITORY = Path(__file__).resolve().parents[1]
_PIN = _REPOSITORY / "conformance" / "upstream" / "UPSTREAM.json"


class ConformanceError(RuntimeError):
    """Raised when checking upstream conformance fails due to tooling or input errors."""


def _normalized(text: str) -> str:
    return re.sub(r"\s+", " ", text).strip()


def _run(*command: str) -> subprocess.CompletedProcess[str]:
    try:
        return subprocess.run(command, capture_output=True, check=False, text=True)  # noqa: S603
    except OSError as exc:
        msg = f"failed to run {command[0]!r}: {exc}"
        raise ConformanceError(msg) from exc


def _spec_commit(checkout: Path, spec: str) -> str:
    result = _run("git", "-C", str(checkout), "log", "-1", "--format=%H", "--", spec)
    commit = result.stdout.strip()
    if result.returncode != 0 or not commit:
        detail = result.stderr.strip() or result.stdout.strip() or "no commit returned"
        msg = f"git log failed for {spec} (exit {result.returncode}): {detail}"
        raise ConformanceError(msg)
    return commit


def _error_codes(bundle: Path) -> list[str]:
    result = _run("uv", "run", "--project", str(_REPOSITORY), "okf-parser", "check", str(bundle))
    if result.returncode not in {0, 1}:
        detail = result.stderr.strip() or result.stdout.strip()
        msg = f"okf-parser check failed for {bundle} (exit {result.returncode}): {detail}"
        raise ConformanceError(msg)
    try:
        payload = json.loads(result.stdout)
    except json.JSONDecodeError as exc:
        detail = result.stderr.strip() or result.stdout.strip()
        msg = f"okf-parser check returned invalid JSON for {bundle}: {exc}: {detail}"
        raise ConformanceError(msg) from exc
    if not isinstance(payload, dict) or not isinstance(payload.get("diagnostics"), list):
        msg = f"okf-parser check returned unexpected payload for {bundle}"
        raise ConformanceError(msg)
    diagnostics = payload["diagnostics"]
    return sorted({item["code"] for item in diagnostics if item["severity"] == "error"})


def check(checkout: Path) -> list[str]:
    """Return one problem line per disagreement between the pin and a checkout."""
    pin = json.loads(_PIN.read_text(encoding="utf-8"))
    problems: list[str] = []

    spec_name = pin["specification"]["path"]
    spec_path = checkout / spec_name
    if not spec_path.is_file():
        msg = f"upstream specification file not found: {spec_path}"
        raise ConformanceError(msg)
    bundles_dir = spec_path.parent / "bundles"
    if not bundles_dir.is_dir():
        msg = f"upstream bundles directory not found: {bundles_dir}"
        raise ConformanceError(msg)

    commit = _spec_commit(checkout, spec_name)
    if commit != pin["commit"]:
        problems.append(f"commit: pinned {pin['commit']}, {spec_name} last changed in {commit}")

    spec = spec_path.read_bytes()
    digest = hashlib.sha256(spec).hexdigest()
    if digest != pin["specification"]["sha256"]:
        problems.append(f"sha256: pinned {pin['specification']['sha256']}, spec is {digest}")

    text = _normalized(spec.decode("utf-8"))
    problems.extend(
        f"clause {clause['id']} (§{clause['section']}) no longer quoted verbatim: {clause['quote']}"
        for clause in pin["clauses"]
        if _normalized(clause["quote"]) not in text
    )

    examples = pin["examples"]
    bundles = sorted(path for path in bundles_dir.iterdir() if path.is_dir())
    problems.extend(
        f"example {name}: pinned but no longer shipped upstream"
        for name in sorted(set(examples) - {bundle.name for bundle in bundles})
    )
    for bundle in bundles:
        codes = _error_codes(bundle)
        expected = examples.get(bundle.name)
        print(f"example {bundle.name}: errors {codes or 'none'}")  # noqa: T201
        if expected is None:
            problems.append(f"example {bundle.name}: new upstream example, not pinned")
        elif codes != sorted(expected):
            problems.append(f"example {bundle.name}: pinned errors {expected}, observed {codes}")
    return problems


def main(argv: list[str] | None = None) -> int:
    """Command-line entry point."""
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("checkout", type=Path, help="local clone of the upstream repository")
    try:
        problems = check(parser.parse_args(argv).checkout)
    except ConformanceError as exc:
        print(f"upstream conformance error: {exc}", file=sys.stderr)  # noqa: T201
        return 2
    for line in problems:
        print(line, file=sys.stderr)  # noqa: T201
    return 1 if problems else 0


if __name__ == "__main__":
    raise SystemExit(main())
