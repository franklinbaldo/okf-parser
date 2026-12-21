# /// script
# requires-python = ">=3.12"
# dependencies = [
#   "okf-parser>=0.45.4,<0.46",
# ]
# ///
# ruff: noqa: T201
"""Make a codebase-to-OKF bundle self-describing through canonical type specs."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

from codebase_okf_contract import (
    SPEC_TEMPLATE,
    TYPE_SPECS,
    is_unauthored_spec_stub,
    render_spec,
)

from okf_parser import ValidationReport, load_bundle, validate_path
from okf_parser.service import init_bundle


class FinalizeError(ValueError):
    """Expected failure while finalizing a generated bundle."""

    @classmethod
    def missing_heading(cls, path: Path) -> FinalizeError:
        """Build an error for a malformed canonical scaffold."""
        return cls(f"init scaffold has no type heading: {path}")

    @classmethod
    def unknown_type(cls, concept_type: str) -> FinalizeError:
        """Build an error for producer vocabulary unknown to this skill."""
        return cls(f"no codebase-to-okf type semantics for {concept_type!r}")

    @classmethod
    def collisions(cls, values: list[object]) -> FinalizeError:
        """Build an error for canonical type-spec path collisions."""
        return cls(f"type-spec path collisions: {values}")

    @classmethod
    def no_fixed_point(cls) -> FinalizeError:
        """Build an error for a scaffold loop that never stabilizes."""
        return cls("type-spec scaffold did not reach a fixed point")

    @classmethod
    def invalid_bundle(cls, root: Path) -> FinalizeError:
        """Build an error for a missing or non-directory bundle root."""
        return cls(f"bundle is not a directory: {root}")

    @classmethod
    def malformed_init_payload(cls) -> FinalizeError:
        """Build an error for an unexpected payload shape from canonical `init`."""
        return cls("canonical init returned a malformed specs payload")


def _type_from_stub(path: Path) -> str:
    """Read the concept type from the heading emitted by canonical `init`."""
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.startswith("# "):
            return line.removeprefix("# ").strip()
    raise FinalizeError.missing_heading(path)


def _render_spec(concept_type: str) -> str:
    """Render authored semantics after `init` has chosen the canonical path."""
    try:
        return render_spec(concept_type)
    except KeyError as exc:
        raise FinalizeError.unknown_type(concept_type) from exc


def _pending_spec_paths(root: Path, created_by_init: list[str]) -> list[str]:
    """Collect newly scaffolded paths plus any unauthored spec stubs already on disk."""
    pending = set(created_by_init)
    types_dir = root / "docs" / "types"
    if types_dir.is_dir():
        for path in sorted(types_dir.glob("*.md")):
            if is_unauthored_spec_stub(path):
                pending.add(path.relative_to(root).as_posix())
    return sorted(pending)


def _missing_type_from_message(message: str) -> str | None:
    prefix = 'type "'
    if not message.startswith(prefix):
        return None
    end = message.find('"', len(prefix))
    if end == -1:
        return None
    return message[len(prefix) : end]


def _check_init_payload(payload: dict[str, object]) -> tuple[list[object], list[str]]:
    raw_specs = payload.get("specs")
    if not isinstance(raw_specs, dict):
        raise FinalizeError.malformed_init_payload()
    raw_collisions = raw_specs.get("collisions")
    raw_created = raw_specs.get("created")
    if not isinstance(raw_collisions, list) or not isinstance(raw_created, list):
        raise FinalizeError.malformed_init_payload()
    collisions: list[object] = list(raw_collisions)
    if collisions:
        raise FinalizeError.collisions(collisions)
    return collisions, [str(item) for item in raw_created]


def _snapshot_types_dir(root: Path) -> tuple[bool, bool, dict[Path, bytes]]:
    docs_dir = root / "docs"
    types_dir = docs_dir / "types"
    files = (
        {path: path.read_bytes() for path in sorted(types_dir.glob("*.md")) if path.is_file()}
        if types_dir.is_dir()
        else {}
    )
    return docs_dir.exists(), types_dir.exists(), files


def _restore_types_dir(root: Path, snapshot: tuple[bool, bool, dict[Path, bytes]]) -> None:
    docs_existed, types_existed, files = snapshot
    docs_dir = root / "docs"
    types_dir = docs_dir / "types"
    if types_dir.is_dir():
        for path in sorted(types_dir.glob("*.md")):
            if path not in files:
                path.unlink(missing_ok=True)
    if files or types_existed:
        types_dir.mkdir(parents=True, exist_ok=True)
        for path, content in files.items():
            path.write_bytes(content)
    if not types_existed and types_dir.is_dir() and not any(types_dir.iterdir()):
        types_dir.rmdir()
    if not docs_existed and docs_dir.is_dir() and not any(docs_dir.iterdir()):
        docs_dir.rmdir()


def _preflight_known_types(root: Path) -> None:
    preview = init_bundle(str(root), SPEC_TEMPLATE, write=False)
    _check_init_payload(preview)
    for relative in _pending_spec_paths(root, []):
        concept_type = _type_from_stub(root / relative)
        if concept_type not in TYPE_SPECS:
            raise FinalizeError.unknown_type(concept_type)
    report = validate_path(root, require_spec=SPEC_TEMPLATE)
    for violation in report.violations:
        if violation.code == "OKF010":
            concept_type = _missing_type_from_message(violation.message)
            if concept_type is not None and concept_type not in TYPE_SPECS:
                raise FinalizeError.unknown_type(concept_type)


def _scaffold_and_author(root: Path) -> list[str]:
    """Run canonical `init` to a fixed point, authoring new and unauthored stubs."""
    _preflight_known_types(root)
    snapshot = _snapshot_types_dir(root)
    authored: list[str] = []
    max_passes = len(TYPE_SPECS) + 2
    try:
        for _ in range(max_passes):
            payload = init_bundle(str(root), SPEC_TEMPLATE, write=True)
            _collisions, created = _check_init_payload(payload)
            batch = _pending_spec_paths(root, created)
            if not batch:
                return sorted(dict.fromkeys(authored))
            for relative in batch:
                path = root / relative
                concept_type = _type_from_stub(path)
                path.write_text(_render_spec(concept_type), encoding="utf-8")
                authored.append(relative)
        raise FinalizeError.no_fixed_point()
    except (OSError, ValueError):
        _restore_types_dir(root, snapshot)
        raise


def _require_bundle(root: Path) -> None:
    """Require a usable bundle directory before entering the orchestration try block."""
    if not root.is_dir():
        raise FinalizeError.invalid_bundle(root)


def _print_errors(report: ValidationReport) -> None:
    """Print validation errors without duplicating parser validation logic."""
    for violation in report.violations:
        if violation.severity.value == "error":
            print(
                f"{violation.path}: {violation.code}: {violation.message}",
                file=sys.stderr,
            )


def build_parser() -> argparse.ArgumentParser:
    """Build the finalizer CLI."""
    parser = argparse.ArgumentParser(
        description="Scaffold and author normative type specs for a generated codebase OKF bundle."
    )
    parser.add_argument("bundle", type=Path, help="generated codebase-to-OKF bundle")
    return parser


def main(argv: list[str] | None = None) -> int:
    """Finalize one generated bundle and verify normative type-spec coverage."""
    args = build_parser().parse_args(argv)
    root = args.bundle.resolve()
    try:
        _require_bundle(root)
        created = _scaffold_and_author(root)
        report = validate_path(
            root,
            require_spec=SPEC_TEMPLATE,
            normative_spec=True,
        )
        bundle = load_bundle(root) if report.is_conformant else None
    except (OSError, ValueError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    if not report.is_conformant or bundle is None:
        _print_errors(report)
        return 1

    spec_count = sum(
        concept.concept_type == "Spec" and concept.path.startswith("docs/types/")
        for concept in bundle.concepts
    )
    print(
        json.dumps(
            {
                "bundle": str(root),
                "conformant": True,
                "created_specs": created,
                "spec_count": spec_count,
            },
            ensure_ascii=False,
            sort_keys=True,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
