# /// script
# requires-python = ">=3.12"
# dependencies = [
#   "okf-parser>=0.45.4,<0.46",
#   "packaging>=26,<27",
# ]
# ///
# ruff: noqa: T201
"""Generate and normatively finalize a Python codebase OKF bundle in one command."""

from __future__ import annotations

import argparse
import json
import shutil
import subprocess
import sys
import tempfile
from enum import StrEnum
from pathlib import Path

from codebase_okf_contract import SPEC_TEMPLATE

from okf_parser import validate_path

SCRIPT_DIR = Path(__file__).resolve().parent
GENERATOR = SCRIPT_DIR / "python_codebase_to_okf.py"
PROJECT_METADATA = SCRIPT_DIR / "python_project_metadata_to_okf.py"
FINALIZER = SCRIPT_DIR / "finalize_codebase_okf.py"


class StepError(RuntimeError):
    """Expected failure from one lower-level recipe in the one-shot pipeline."""

    def __init__(self, exit_code: int) -> None:
        """Remember the lower-level exit classification without duplicating diagnostics."""
        super().__init__()
        self.exit_code = exit_code


class OutputBoundaryError(ValueError):
    """Expected destination boundary error before or during staging promotion."""

    @classmethod
    def source_missing(cls, source_root: Path) -> OutputBoundaryError:
        """Build an error when the source root is not an existing directory."""
        return cls(f"source is not a directory: {source_root}")

    @classmethod
    def filesystem_root(cls) -> OutputBoundaryError:
        """Build an error when output points to a filesystem root."""
        return cls("refusing to use a filesystem root as output")

    @classmethod
    def source_ancestor(cls) -> OutputBoundaryError:
        """Build an error when output contains or equals the source tree."""
        return cls("output must not be the source root or one of its ancestors")

    @classmethod
    def not_directory(cls, output_root: Path) -> OutputBoundaryError:
        """Build an error when an existing output path is not a directory."""
        return cls(f"output exists and is not a directory: {output_root}")

    @classmethod
    def non_empty(cls) -> OutputBoundaryError:
        """Build an error when output is non-empty and --force was not passed."""
        return cls("output is not empty; pass --force to replace it")


def _is_under(path: Path, parent: Path) -> bool:
    """Return whether path is equal to or below parent."""
    try:
        path.relative_to(parent)
    except ValueError:
        return False
    return True


def _validate_boundaries(source_root: Path, output_root: Path, *, force: bool) -> None:
    """Validate source and destination boundaries before creating any staging files."""
    if not source_root.is_dir():
        raise OutputBoundaryError.source_missing(source_root)
    if output_root == Path(output_root.anchor):
        raise OutputBoundaryError.filesystem_root()
    if output_root == source_root or _is_under(source_root, output_root):
        raise OutputBoundaryError.source_ancestor()
    if output_root.exists():
        if not output_root.is_dir():
            raise OutputBoundaryError.not_directory(output_root)
        if any(output_root.iterdir()) and not force:
            raise OutputBoundaryError.non_empty()


def _missing_parents(directory: Path) -> list[Path]:
    """Return non-existent parent directories from deepest to shallowest."""
    missing: list[Path] = []
    current = directory
    while not current.exists():
        missing.append(current)
        if current.parent == current:
            break
        current = current.parent
    return missing


def _cleanup_empty_parents(created_parents: list[Path]) -> None:
    """Remove empty parent directories created only for staging on failure."""
    for directory in created_parents:
        try:
            directory.rmdir()
        except OSError:
            break


class PromotionState(StrEnum):
    """Explicit state machine for promoting staging_dir into output_root."""

    STAGING = "staging"
    BACKED_UP = "backed_up"
    PROMOTED = "promoted"
    ROLLED_BACK = "rolled_back"
    ROLLBACK_FAILED = "rollback_failed"


def _is_under(path: Path, parent: Path) -> bool:
    try:
        path.relative_to(parent)
    except ValueError:
        return False
    return True


def _promote_staging(staging_dir: Path, output_root: Path, *, force: bool) -> None:
    """Atomically promote a validated staging bundle into output_root on the same filesystem."""
    if not output_root.exists():
        staging_dir.rename(output_root)
        return
    if not output_root.is_dir():
        raise OutputBoundaryError.not_directory(output_root)
    if any(output_root.iterdir()) and not force:
        raise OutputBoundaryError.non_empty()

    backup_holder = Path(
        tempfile.mkdtemp(
            prefix=f".{output_root.name[:40]}.okf-backup-",
            dir=output_root.parent,
        )
    )
    backup_path = backup_holder / "previous"
    state = PromotionState.STAGING
    try:
        output_root.rename(backup_path)
        state = PromotionState.BACKED_UP
        staging_dir.rename(output_root)
        state = PromotionState.PROMOTED
    except OSError:
        if state == PromotionState.BACKED_UP and backup_path.exists():
            try:
                backup_path.rename(output_root)
                state = PromotionState.ROLLED_BACK
            except OSError:
                state = PromotionState.ROLLBACK_FAILED
        raise
    finally:
        if state in {
            PromotionState.STAGING,
            PromotionState.PROMOTED,
            PromotionState.ROLLED_BACK,
        }:
            shutil.rmtree(backup_holder, ignore_errors=True)


def _run(script: Path, args: list[str]) -> subprocess.CompletedProcess[str]:
    """Run one trusted sibling recipe with the current PEP 723 environment."""
    return subprocess.run(  # noqa: S603
        [sys.executable, str(script), *args],
        check=False,
        capture_output=True,
        text=True,
    )


def _payload(result: subprocess.CompletedProcess[str], step: str) -> dict[str, object] | None:
    """Decode one successful recipe payload or report a malformed contract."""
    try:
        value = json.loads(result.stdout)
    except json.JSONDecodeError:
        print(f"error: {step} returned non-JSON success output", file=sys.stderr)
        if result.stdout:
            print(result.stdout, file=sys.stderr, end="")
        return None
    if not isinstance(value, dict):
        print(f"error: {step} returned a non-object JSON payload", file=sys.stderr)
        return None
    return value


def _relay_failure(result: subprocess.CompletedProcess[str], step: str) -> int:
    """Preserve the lower-level recipe diagnostic and exit classification."""
    print(f"error: {step} failed", file=sys.stderr)
    if result.stderr:
        print(result.stderr, file=sys.stderr, end="")
    elif result.stdout:
        print(result.stdout, file=sys.stderr, end="")
    return result.returncode or 2


def _require_step(script: Path, args: list[str], step: str) -> dict[str, object]:
    """Run one pipeline step and raise after relaying any user-facing failure."""
    result = _run(script, args)
    if result.returncode != 0:
        raise StepError(_relay_failure(result, step))
    payload = _payload(result, step)
    if payload is None:
        raise StepError(2)
    return payload


def _int_field(payload: dict[str, object], key: str) -> int:
    """Safely read an integer field from a JSON object payload."""
    value = payload.get(key, 0)
    if isinstance(value, bool) or not isinstance(value, int):
        return 0
    return value


def build_parser() -> argparse.ArgumentParser:
    """Build the one-shot codebase projection CLI."""
    parser = argparse.ArgumentParser(
        description="Generate a Python OKF projection and finalize its normative type specs."
    )
    parser.add_argument("source", type=Path, help="Python project/source tree")
    parser.add_argument("output", type=Path, help="OKF bundle destination")
    parser.add_argument(
        "--force",
        action="store_true",
        help="replace a non-empty output directory",
    )
    parser.add_argument(
        "--exclude-dir",
        action="append",
        default=[],
        help="additional directory name to exclude; may repeat",
    )
    return parser


def _build_generation_args(
    source_root: Path, staging_dir: Path, output_root: Path, exclude_dirs: list[str]
) -> list[str]:
    generation_args = [str(source_root), str(staging_dir)]
    if _is_under(output_root, source_root):
        generation_args.extend(["--exclude-path", str(output_root)])
    for name in exclude_dirs:
        generation_args.extend(["--exclude-dir", name])
    return generation_args


def _validate_staged_bundle(staging_dir: Path, finalization: dict[str, object]) -> bool:
    if finalization.get("conformant") is not True:
        print("error: type finalization did not report conformant=true", file=sys.stderr)
        return False
    report = validate_path(staging_dir, require_spec=SPEC_TEMPLATE, normative_spec=True)
    if not report.is_conformant:
        for violation in report.violations:
            if violation.severity.value == "error":
                print(
                    f"{violation.path}: {violation.code}: {violation.message}",
                    file=sys.stderr,
                )
        return False
    return True


def main(argv: list[str] | None = None) -> int:
    """Run source, manifest, and normative finalization as one agent-facing transaction."""
    args = build_parser().parse_args(argv)
    source_root = args.source.resolve()
    output_root = args.output.resolve()

    created_parents: list[Path] = []
    staging_holder: Path | None = None
    promoted = False
    try:
        _validate_boundaries(source_root, output_root, force=args.force)
        created_parents = _missing_parents(output_root.parent)
        output_root.parent.mkdir(parents=True, exist_ok=True)
        staging_holder = Path(
            tempfile.mkdtemp(
                prefix=f".{output_root.name[:40]}.okf-stage-",
                dir=output_root.parent,
            )
        )
        staging_dir = staging_holder / "bundle"
        generation_args = _build_generation_args(
            source_root, staging_dir, output_root, args.exclude_dir
        )

        generation = _require_step(GENERATOR, generation_args, "generation")
        metadata = _require_step(
            PROJECT_METADATA,
            [str(source_root), str(staging_dir)],
            "project metadata projection",
        )
        finalization = _require_step(FINALIZER, [str(staging_dir)], "type finalization")
        if not _validate_staged_bundle(staging_dir, finalization):
            return 1
        _promote_staging(staging_dir, output_root, force=args.force)
        promoted = True
    except StepError as exc:
        return exc.exit_code
    except (OSError, ValueError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    finally:
        if staging_holder is not None:
            shutil.rmtree(staging_holder, ignore_errors=True)
        if not promoted:
            _cleanup_empty_parents(created_parents)

    source_concepts = _int_field(generation, "concepts")
    manifest_concepts = _int_field(metadata, "concepts")
    projected_concepts = source_concepts + manifest_concepts
    spec_count = _int_field(finalization, "spec_count")
    print(
        json.dumps(
            {
                **generation,
                "output": str(output_root),
                "concepts": projected_concepts,
                "source_concepts": source_concepts,
                "manifest_concepts": manifest_concepts,
                "manifest": metadata.get("manifest"),
                "projects": metadata.get("projects", 0),
                "dependencies": metadata.get("dependencies", 0),
                "dependency_groups": metadata.get("dependency_groups", []),
                "created_specs": finalization.get("created_specs", []),
                "spec_count": spec_count,
                "total_concepts": projected_concepts + spec_count,
                "normative_specs": True,
            },
            ensure_ascii=False,
            sort_keys=True,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
