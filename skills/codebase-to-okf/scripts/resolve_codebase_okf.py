# /// script
# requires-python = ">=3.12"
# dependencies = [
#   "okf-parser>=0.45.4,<0.46",
# ]
# ///
# ruff: noqa: T201
"""Add conservative source-tree import-resolution claims to a codebase OKF bundle."""

from __future__ import annotations

import argparse
import hashlib
import json
import posixpath
import sys
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path, PurePosixPath
from typing import Any, NoReturn

from codebase_okf_contract import (
    GENERATED_BY,
    RESOLUTION_METHOD,
    RESOLUTION_TYPE,
    SPEC_TEMPLATE,
    ResolutionStatus,
    is_own_generated_concept,
    is_unauthored_spec_stub,
    load_concept_rows,
    render_spec,
)

from okf_parser import validate_path
from okf_parser.service import init_bundle


class ResolutionError(ValueError):
    """Expected user-facing failure while resolving projected imports."""


class TargetMatchKind(StrEnum):
    """Classification of matching one syntax import target against projected modules."""

    UNIQUE = "unique"
    AMBIGUOUS = "ambiguous"
    NOT_FOUND = "not-found"
    OUT_OF_BOUNDS = "out-of-bounds"


@dataclass(frozen=True)
class ModuleTarget:
    """One uniquely matched projected module for an import target."""

    target: str
    absolute_target: str
    module: str
    path: str


@dataclass(frozen=True)
class TargetMatch:
    """Result of resolving one syntax import target against projected modules."""

    raw_target: str
    kind: TargetMatchKind
    module_target: ModuleTarget | None = None


@dataclass(frozen=True)
class ImportObservation:
    """One syntax-level import concept loaded from the generated bundle."""

    path: str
    title: str
    source_path: str
    targets: tuple[str, ...]


@dataclass(frozen=True)
class ImportResolutionResult:
    """Per-import resolution outcome computed before writing concepts."""

    observation: ImportObservation
    target_matches: tuple[TargetMatch, ...]

    @property
    def matches(self) -> tuple[ModuleTarget, ...]:
        """Return uniquely matched projected module targets in observation order."""
        return tuple(
            item.module_target
            for item in self.target_matches
            if item.kind == TargetMatchKind.UNIQUE and item.module_target is not None
        )

    @property
    def unresolved_matches(self) -> tuple[TargetMatch, ...]:
        """Return non-unique target matches in observation order."""
        return tuple(item for item in self.target_matches if item.kind != TargetMatchKind.UNIQUE)

    @property
    def unresolved(self) -> tuple[str, ...]:
        """Return raw target strings that did not resolve uniquely."""
        return tuple(item.raw_target for item in self.unresolved_matches)

    @property
    def status(self) -> ResolutionStatus:
        """Classify the aggregate resolution status for this import observation."""
        if not self.matches:
            return ResolutionStatus.SYNTACTIC_UNRESOLVED
        if self.unresolved:
            return ResolutionStatus.SOURCE_TREE_PARTIAL
        return ResolutionStatus.SOURCE_TREE_RESOLVED

    @property
    def has_resolution_concept(self) -> bool:
        """Return whether this import warrants emitting a CodeImportResolution concept."""
        return bool(self.matches)


def _fail(message: str) -> NoReturn:
    """Raise an expected resolution failure."""
    raise ResolutionError(message)


def _rows(root: Path) -> list[dict[str, Any]]:
    """Load concepts from a conformant bundle with frontmatter flattened into dicts."""
    return load_concept_rows(root)


def _module_package(module: str, source_path: str) -> tuple[str, ...]:
    """Return the package path segments for a module."""
    parts = tuple(part for part in module.split(".") if part)
    if PurePosixPath(source_path).name == "__init__.py":
        return parts
    return parts[:-1]


def _absolute_target(target: str, source_module: str, source_path: str) -> str | None:
    """Resolve relative import dots against the importing module's package."""
    if not target.startswith("."):
        return target
    level = len(target) - len(target.lstrip("."))
    remainder = target[level:]
    package = _module_package(source_module, source_path)
    climb = level - 1
    if climb > len(package):
        return None
    base = package[: len(package) - climb] if climb else package
    tail = tuple(part for part in remainder.split(".") if part)
    resolved = (*base, *tail)
    return ".".join(resolved) if resolved else None


def _match_target(
    target: str,
    source_module: str,
    source_path: str,
    modules: dict[str, list[str]],
) -> TargetMatch:
    """Resolve one import target using longest-prefix matching, stopping on ambiguity."""
    absolute = _absolute_target(target, source_module, source_path)
    if absolute is None:
        return TargetMatch(raw_target=target, kind=TargetMatchKind.OUT_OF_BOUNDS)
    parts = absolute.split(".")
    for size in range(len(parts), 0, -1):
        candidate = ".".join(parts[:size])
        paths = modules.get(candidate, [])
        if len(paths) == 1:
            return TargetMatch(
                raw_target=target,
                kind=TargetMatchKind.UNIQUE,
                module_target=ModuleTarget(target, absolute, candidate, paths[0]),
            )
        if len(paths) > 1:
            return TargetMatch(raw_target=target, kind=TargetMatchKind.AMBIGUOUS)
    return TargetMatch(raw_target=target, kind=TargetMatchKind.NOT_FOUND)


def _match_module(
    target: str,
    source_module: str,
    source_path: str,
    modules: dict[str, list[str]],
) -> ModuleTarget | None:
    """Return the unique ModuleTarget for one import target, or None if unresolved."""
    return _match_target(target, source_module, source_path, modules).module_target


def _imports_and_modules(
    rows: list[dict[str, Any]],
) -> tuple[list[ImportObservation], dict[str, list[str]], dict[str, str]]:
    """Index projected modules and collect CodeImport observations."""
    imports: list[ImportObservation] = []
    modules: dict[str, list[str]] = {}
    module_by_source: dict[str, str] = {}
    for row in rows:
        if row["type"] == "CodeModule":
            module = str(row.get("module", ""))
            source_path = str(row.get("source_path", ""))
            if module:
                modules.setdefault(module, []).append(str(row["path"]))
                module_by_source[source_path] = module
        elif row["type"] == "CodeImport":
            raw_targets = row.get("targets", [])
            if not isinstance(raw_targets, list) or not all(
                isinstance(item, str) for item in raw_targets
            ):
                _fail(f"CodeImport targets must be a list of strings: {row['path']}")
            imports.append(
                ImportObservation(
                    path=str(row["path"]),
                    title=str(row.get("title", "")),
                    source_path=str(row.get("source_path", "")),
                    targets=tuple(raw_targets),
                )
            )
    return imports, modules, module_by_source


def _stable_filename(import_path: str) -> str:
    """Build a deterministic filename for a resolution concept."""
    digest = hashlib.sha256(import_path.encode()).hexdigest()[:12]
    return f"import-resolution-{digest}.md"


def _frontmatter(fields: dict[str, object]) -> str:
    """Render deterministic JSON frontmatter accepted by OKF."""
    return json.dumps(fields, ensure_ascii=False, indent=2, sort_keys=True)


def _relative_link(from_path: str, to_path: str) -> str:
    """Return a bundle-relative POSIX link between two concept paths."""
    start = PurePosixPath(from_path).parent.as_posix()
    return posixpath.relpath(to_path, start=start)


def _render_resolution(output_path: str, result: ImportResolutionResult) -> str:
    """Render one CodeImportResolution Markdown document."""
    observation = result.observation
    status = result.status
    matches = result.matches
    unresolved = list(result.unresolved)
    resolved_modules = list(dict.fromkeys(item.module for item in matches))
    fields: dict[str, object] = {
        "type": RESOLUTION_TYPE,
        "title": f"{observation.source_path}: {observation.title}",
        "source_path": observation.source_path,
        "source_import": observation.path,
        "targets": list(observation.targets),
        "resolved_modules": resolved_modules,
        "resolution": status.value,
        "resolution_method": RESOLUTION_METHOD,
        "generated_by": GENERATED_BY,
    }
    if unresolved:
        fields["unresolved_targets"] = unresolved

    body = [
        f"# {observation.source_path}: {observation.title}",
        "",
        f"Observed import: [{observation.path}]({_relative_link(output_path, observation.path)}).",
        "",
        f"Resolution status: `{status.value}` via `{RESOLUTION_METHOD}`.",
        "",
        "This claim only says that import text maps uniquely to projected "
        "modules in this source tree.",
        "It does not prove Python runtime import selection, import hooks, "
        "monkey-patching, or symbol dispatch.",
        "",
        "## Projected module matches",
        "",
    ]
    for match in matches:
        link = _relative_link(output_path, match.path)
        body.append(
            f"- `{match.target}` → [{match.module}]({link}) from normalized target "
            f"`{match.absolute_target}`"
        )
    if result.unresolved_matches:
        body.extend(["", "## Unresolved targets", ""])
        body.extend(
            f"- `{item.raw_target}` ({item.kind.value})" for item in result.unresolved_matches
        )

    return f"---\n{_frontmatter(fields)}\n---\n\n{'\n'.join(body).rstrip()}\n"


def _is_own_resolution(path: Path) -> bool:
    """Return whether a file in resolutions/ was generated by this skill."""
    return is_own_generated_concept(path, RESOLUTION_TYPE)


def _clear_previous(root: Path) -> None:
    """Remove prior generated resolution concepts and clean up an empty resolutions/ dir."""
    directory = root / "resolutions"
    if not directory.is_dir():
        return
    for path in sorted(directory.glob("import-resolution-*.md")):
        if _is_own_resolution(path):
            path.unlink()
    if not any(directory.iterdir()):
        directory.rmdir()


def _resolve_imports(
    imports: list[ImportObservation],
    modules: dict[str, list[str]],
    module_by_source: dict[str, str],
) -> tuple[ImportResolutionResult, ...]:
    """Compute per-import resolution outcomes without writing to disk."""
    results: list[ImportResolutionResult] = []
    for observation in imports:
        source_module = module_by_source.get(observation.source_path, "")
        target_matches = tuple(
            _match_target(
                target,
                source_module,
                observation.source_path,
                modules,
            )
            for target in observation.targets
        )
        results.append(
            ImportResolutionResult(
                observation=observation,
                target_matches=target_matches,
            )
        )
    return tuple(results)


def _write_resolutions(
    root: Path,
    results: tuple[ImportResolutionResult, ...],
) -> None:
    """Write resolution concepts for imports with at least one unique local match."""
    writable = [result for result in results if result.has_resolution_concept]
    if not writable:
        return
    directory = root / "resolutions"
    directory.mkdir(parents=True, exist_ok=True)
    for result in writable:
        filename = _stable_filename(result.observation.path)
        relative = f"resolutions/{filename}"
        (root / relative).write_text(
            _render_resolution(relative, result),
            encoding="utf-8",
        )


def _author_spec(root: Path) -> list[str]:
    """Ensure the canonical CodeImportResolution type specification is authored."""
    payload = init_bundle(str(root), SPEC_TEMPLATE, write=True)
    raw_specs = payload.get("specs")
    if not isinstance(raw_specs, dict):
        _fail("canonical init returned a malformed specs payload")
    raw_collisions = raw_specs.get("collisions")
    raw_created = raw_specs.get("created")
    if not isinstance(raw_collisions, list) or not isinstance(raw_created, list):
        _fail("canonical init returned a malformed specs payload")
    collisions = list(raw_collisions)
    if collisions:
        _fail(f"type-spec path collisions: {collisions}")

    pending = {str(item) for item in raw_created}
    spec_relative = "docs/types/codeimportresolution.md"
    spec_path = root / spec_relative
    if spec_path.is_file() and is_unauthored_spec_stub(spec_path):
        pending.add(spec_relative)

    authored: list[str] = []
    for relative in sorted(pending):
        path = root / relative
        if path.name != "codeimportresolution.md":
            _fail(f"unexpected missing type specification: {relative}")
        path.write_text(render_spec(RESOLUTION_TYPE), encoding="utf-8")
        authored.append(relative)
    return authored


def build_parser() -> argparse.ArgumentParser:
    """Build the source-tree import resolver CLI."""
    parser = argparse.ArgumentParser(
        description=(
            "Resolve only uniquely matched local imports in a generated codebase OKF bundle."
        )
    )
    parser.add_argument("bundle", type=Path, help="normatively finalized codebase OKF bundle")
    return parser


def _is_recoverable_resolution_spec_violation(report: object) -> bool:
    violations = getattr(report, "violations", ())
    error_violations = [item for item in violations if item.severity.value == "error"]
    if not error_violations:
        return False
    return all(
        item.code in {"OKF010", "OKF011"} and item.path == "docs/types/codeimportresolution.md"
        for item in error_violations
    )


def _snapshot_resolution_state(
    root: Path,
) -> tuple[bool, dict[Path, bytes], bool, bool, bytes | None]:
    res_dir = root / "resolutions"
    res_files = (
        {path: path.read_bytes() for path in sorted(res_dir.glob("*.md")) if path.is_file()}
        if res_dir.is_dir()
        else {}
    )
    docs_dir = root / "docs"
    types_dir = docs_dir / "types"
    spec_path = types_dir / "codeimportresolution.md"
    spec_bytes = spec_path.read_bytes() if spec_path.is_file() else None
    return res_dir.exists(), res_files, docs_dir.exists(), types_dir.exists(), spec_bytes


def _restore_resolution_state(
    root: Path,
    snapshot: tuple[bool, dict[Path, bytes], bool, bool, bytes | None],
) -> None:
    res_existed, res_files, docs_existed, types_existed, spec_bytes = snapshot
    res_dir = root / "resolutions"
    if res_dir.is_dir():
        for path in sorted(res_dir.glob("*.md")):
            if path not in res_files:
                path.unlink(missing_ok=True)
    if res_files or res_existed:
        res_dir.mkdir(parents=True, exist_ok=True)
        for path, content in res_files.items():
            path.write_bytes(content)
    if not res_existed and res_dir.is_dir() and not any(res_dir.iterdir()):
        res_dir.rmdir()

    docs_dir = root / "docs"
    types_dir = docs_dir / "types"
    spec_path = types_dir / "codeimportresolution.md"
    if spec_bytes is None:
        spec_path.unlink(missing_ok=True)
    else:
        types_dir.mkdir(parents=True, exist_ok=True)
        spec_path.write_bytes(spec_bytes)
    if not types_existed and types_dir.is_dir() and not any(types_dir.iterdir()):
        types_dir.rmdir()
    if not docs_existed and docs_dir.is_dir() and not any(docs_dir.iterdir()):
        docs_dir.rmdir()


def main(argv: list[str] | None = None) -> int:
    """Resolve local module matches while preserving syntax observations."""
    args = build_parser().parse_args(argv)
    root = args.bundle.resolve()
    snapshot: tuple[bool, dict[Path, bytes], bool, bool, bytes | None] | None = None
    try:
        before = validate_path(root, require_spec=SPEC_TEMPLATE, normative_spec=True)
        if not before.is_conformant and not _is_recoverable_resolution_spec_violation(before):
            _fail("bundle must be normatively conformant before resolution")
        rows = _rows(root)
        imports, modules, module_by_source = _imports_and_modules(rows)
        results = _resolve_imports(imports, modules, module_by_source)
        snapshot = _snapshot_resolution_state(root)
        _clear_previous(root)
        _write_resolutions(root, results)
        created_specs = _author_spec(root)
        after = validate_path(root, require_spec=SPEC_TEMPLATE, normative_spec=True)
        if not after.is_conformant:
            _fail("resolved bundle is not normatively conformant")
    except (OSError, TypeError, ValueError) as exc:
        if snapshot is not None:
            _restore_resolution_state(root, snapshot)
        print(f"error: {exc}", file=sys.stderr)
        return 2

    resolved = sum(item.status == ResolutionStatus.SOURCE_TREE_RESOLVED for item in results)
    partial = sum(item.status == ResolutionStatus.SOURCE_TREE_PARTIAL for item in results)
    unresolved_only = sum(item.status == ResolutionStatus.SYNTACTIC_UNRESOLVED for item in results)

    print(
        json.dumps(
            {
                "imports": len(imports),
                "resolved": resolved,
                "partial": partial,
                "unresolved": unresolved_only,
                "resolution_concepts": resolved + partial,
                "created_specs": created_specs,
                "resolution_method": RESOLUTION_METHOD,
                "conformant": True,
            },
            ensure_ascii=False,
            sort_keys=True,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
