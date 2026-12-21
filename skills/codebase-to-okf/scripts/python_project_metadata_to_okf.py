# /// script
# requires-python = ">=3.12"
# dependencies = [
#   "okf-parser>=0.45.4,<0.46",
#   "packaging>=26,<27",
# ]
# ///
# ruff: noqa: T201
"""Project PEP 621 project metadata into an existing codebase OKF bundle."""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
import tomllib
from dataclasses import dataclass
from pathlib import Path, PurePosixPath
from typing import NoReturn

from codebase_okf_contract import GENERATED_BY, ResolutionStatus, is_own_generated_concept
from packaging.requirements import InvalidRequirement, Requirement

from okf_parser import validate_path

PROJECT_TYPE = "CodeProject"
DEPENDENCY_TYPE = "CodeDependency"
MANIFEST_NAME = "pyproject.toml"


class ManifestError(ValueError):
    """Expected user-facing failure while projecting a Python project manifest."""


@dataclass(frozen=True)
class DependencyRecord:
    """One dependency declaration parsed from PEP 621 metadata."""

    group: str
    declaration: str
    name: str
    extras: tuple[str, ...]
    specifier: str
    marker: str
    url: str


def _fail(message: str) -> NoReturn:
    """Raise an expected manifest projection failure."""
    raise ManifestError(message)


def _frontmatter(fields: dict[str, object]) -> str:
    """Render deterministic JSON frontmatter accepted by the OKF YAML parser."""
    return json.dumps(fields, ensure_ascii=False, indent=2, sort_keys=True)


def _slug(value: str) -> str:
    """Return a small filename-safe slug for human-readable generated paths."""
    cleaned = "".join(char.lower() if char.isalnum() else "-" for char in value)
    compact = "-".join(part for part in cleaned.split("-") if part)
    return compact[:72] or "item"


def _stable_filename(prefix: str, label: str, identity: str) -> str:
    """Return a deterministic collision-resistant generated Markdown filename."""
    digest = hashlib.sha256(identity.encode()).hexdigest()[:10]
    return f"{prefix}-{_slug(label)}-{digest}.md"


def _parse_requirement(group: str, declaration: str) -> DependencyRecord:
    """Parse one PEP 508 requirement while preserving its authored declaration."""
    try:
        requirement = Requirement(declaration)
    except InvalidRequirement as exc:
        _fail(f"invalid dependency declaration in {group!r}: {declaration!r}: {exc}")
    return DependencyRecord(
        group=group,
        declaration=declaration,
        name=requirement.name,
        extras=tuple(sorted(requirement.extras)),
        specifier=str(requirement.specifier),
        marker=str(requirement.marker or ""),
        url=requirement.url or "",
    )


def _parse_dependency_group(
    group: str,
    values: object,
    field_name: str,
) -> list[DependencyRecord]:
    """Validate and parse one PEP 621 dependency array."""
    if not isinstance(values, list):
        _fail(f"{field_name} must be an array of PEP 508 strings")
    parsed: list[DependencyRecord] = []
    for item in values:
        if not isinstance(item, str):
            _fail(f"{field_name} must be an array of PEP 508 strings")
        parsed.append(_parse_requirement(group, item))
    return parsed


def _dependency_records(project: dict[str, object]) -> tuple[DependencyRecord, ...]:
    """Collect PEP 621 runtime and optional dependency declarations in stable order."""
    records = _parse_dependency_group(
        "runtime",
        project.get("dependencies", []),
        "[project].dependencies",
    )
    optional = project.get("optional-dependencies", {})
    if not isinstance(optional, dict):
        _fail("[project].optional-dependencies must be a table")
    optional_by_group: dict[str, object] = {}
    for key, values in optional.items():
        if not isinstance(key, str):
            _fail("[project].optional-dependencies keys must be strings")
        optional_by_group[key] = values
    for group in sorted(optional_by_group):
        records.extend(
            _parse_dependency_group(
                f"optional:{group}",
                optional_by_group[group],
                f"[project].optional-dependencies.{group}",
            )
        )
    return tuple(records)


def _render_dependency(
    project_name: str,
    project_path: str,
    record: DependencyRecord,
) -> str:
    """Render one manifest-level dependency declaration as an OKF concept."""
    fields: dict[str, object] = {
        "type": DEPENDENCY_TYPE,
        "title": f"{record.name} ({record.group})",
        "ecosystem": "python",
        "manifest_path": MANIFEST_NAME,
        "project": project_name,
        "project_concept": project_path,
        "group": record.group,
        "declaration": record.declaration,
        "dependency_name": record.name,
        "resolution": ResolutionStatus.MANIFEST_DECLARED.value,
        "generated_by": GENERATED_BY,
    }
    if record.extras:
        fields["extras"] = list(record.extras)
    if record.specifier:
        fields["specifier"] = record.specifier
    if record.marker:
        fields["marker"] = record.marker
    if record.url:
        fields["url"] = record.url

    project_link = PurePosixPath("..").joinpath(project_path).as_posix()
    body = [
        f"# {record.name} ({record.group})",
        "",
        f"Declared by [{project_name}]({project_link}) in `{MANIFEST_NAME}`.",
        "",
        f"Authored requirement: `{record.declaration}`.",
        "",
        f"Resolution status: `{ResolutionStatus.MANIFEST_DECLARED.value}`.",
        "",
        "This concept proves only that the dependency is declared in project metadata. It does ",
        "not prove installation, import, reachability, or runtime use.",
    ]
    return f"---\n{_frontmatter(fields)}\n---\n\n{'\n'.join(body)}\n"


def _render_project(
    project: dict[str, object],
    dependencies: tuple[DependencyRecord, ...],
    dependency_paths: tuple[str, ...],
) -> str:
    """Render the project manifest summary and links to dependency declarations."""
    name = str(project.get("name") or "python-project")
    fields: dict[str, object] = {
        "type": PROJECT_TYPE,
        "title": name,
        "ecosystem": "python",
        "manifest_path": MANIFEST_NAME,
        "name": name,
        "generated_by": GENERATED_BY,
    }
    for key in ("version", "description", "requires-python"):
        value = project.get(key)
        if isinstance(value, str) and value:
            fields[key.replace("-", "_")] = value
    dynamic = project.get("dynamic")
    if isinstance(dynamic, list) and all(isinstance(item, str) for item in dynamic) and dynamic:
        fields["dynamic_fields"] = dynamic
    groups = list(dict.fromkeys(record.group for record in dependencies))
    if groups:
        fields["dependency_groups"] = groups

    body = [
        f"# {name}",
        "",
        f"Project metadata observed in `{MANIFEST_NAME}`.",
        "",
        "This is authored manifest evidence, not an environment snapshot.",
    ]
    if dependency_paths:
        body.extend(["", "## Declared dependencies", ""])
        for record, path in zip(dependencies, dependency_paths, strict=True):
            link = PurePosixPath("..").joinpath(path).as_posix()
            body.append(f"- [{record.name} — {record.group}]({link})")
    return f"---\n{_frontmatter(fields)}\n---\n\n{'\n'.join(body)}\n"


def _is_own_concept(path: Path, expected_type: str) -> bool:
    """Return whether a generated Markdown file belongs to this metadata projector."""
    return is_own_generated_concept(path, expected_type)


def _clear_previous(root: Path) -> None:
    """Remove only prior manifest concepts generated by this recipe."""
    generated_dirs = (("project", PROJECT_TYPE), ("dependencies", DEPENDENCY_TYPE))
    for directory, expected_type in generated_dirs:
        target = root / directory
        if not target.is_dir():
            continue
        for path in sorted(target.glob("*.md")):
            if _is_own_concept(path, expected_type):
                path.unlink()
        if not any(target.iterdir()):
            target.rmdir()


def _load_project(source: Path) -> dict[str, object] | None:
    """Load the standard PEP 621 project table, returning None when absent."""
    manifest = source / MANIFEST_NAME
    if not manifest.is_file():
        return None
    try:
        payload = tomllib.loads(manifest.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as exc:
        _fail(f"cannot parse {MANIFEST_NAME}: {exc}")
    project = payload.get("project")
    if project is None:
        return None
    if not isinstance(project, dict):
        _fail("[project] must be a TOML table")
    return project


def _snapshot_metadata_dirs(
    root: Path,
) -> dict[str, tuple[bool, dict[Path, bytes]]]:
    snapshot: dict[str, tuple[bool, dict[Path, bytes]]] = {}
    for directory in ("project", "dependencies"):
        target = root / directory
        files = (
            {path: path.read_bytes() for path in sorted(target.glob("*.md")) if path.is_file()}
            if target.is_dir()
            else {}
        )
        snapshot[directory] = (target.exists(), files)
    return snapshot


def _restore_metadata_dirs(
    root: Path,
    snapshot: dict[str, tuple[bool, dict[Path, bytes]]],
) -> None:
    for directory, (existed, files) in snapshot.items():
        target = root / directory
        if target.is_dir():
            for path in sorted(target.glob("*.md")):
                if path not in files:
                    path.unlink(missing_ok=True)
        if files or existed:
            target.mkdir(parents=True, exist_ok=True)
            for path, content in files.items():
                path.write_bytes(content)
        if not existed and target.is_dir() and not any(target.iterdir()):
            target.rmdir()


def _write_projection(source: Path, root: Path) -> tuple[int, int, list[str]]:
    """Validate and render metadata before clearing prior concepts, then write to disk."""
    project = _load_project(source)
    if project is None:
        _clear_previous(root)
        return 0, 0, []

    raw_dependencies = _dependency_records(project)
    deduped_dependencies: list[DependencyRecord] = []
    seen_dep_keys: set[tuple[str, str]] = set()
    for record in raw_dependencies:
        key = (record.group, record.declaration)
        if key not in seen_dep_keys:
            seen_dep_keys.add(key)
            deduped_dependencies.append(record)
    dependencies = tuple(deduped_dependencies)

    project_name = str(project.get("name") or "python-project")
    identity = f"{MANIFEST_NAME}:{project_name}"
    project_filename = _stable_filename("project", project_name, identity)
    project_path = f"project/{project_filename}"

    existing_project = root / project_path
    if existing_project.exists() and not _is_own_concept(existing_project, PROJECT_TYPE):
        _fail(f"refusing to overwrite non-generated concept: {project_path}")

    rendered_dependencies: list[tuple[str, str]] = []
    seen_dep_paths: set[str] = set()
    for record in dependencies:
        dep_identity = f"{project_name}:{record.group}:{record.declaration}"
        filename = _stable_filename("dependency", record.name, dep_identity)
        relative = f"dependencies/{filename}"
        if relative in seen_dep_paths:
            _fail(f"dependency concept path collision: {relative}")
        seen_dep_paths.add(relative)
        existing_dep = root / relative
        if existing_dep.exists() and not _is_own_concept(existing_dep, DEPENDENCY_TYPE):
            _fail(f"refusing to overwrite non-generated concept: {relative}")
        rendered_dependencies.append(
            (relative, _render_dependency(project_name, project_path, record))
        )
    rendered_project = _render_project(
        project,
        dependencies,
        tuple(relative for relative, _ in rendered_dependencies),
    )

    _clear_previous(root)
    if rendered_dependencies:
        (root / "dependencies").mkdir(parents=True, exist_ok=True)
        for relative, content in rendered_dependencies:
            (root / relative).write_text(content, encoding="utf-8")

    (root / "project").mkdir(parents=True, exist_ok=True)
    (root / project_path).write_text(rendered_project, encoding="utf-8")
    groups = list(dict.fromkeys(record.group for record in dependencies))
    return 1, len(dependencies), groups


def build_parser() -> argparse.ArgumentParser:
    """Build the project-manifest projection CLI."""
    parser = argparse.ArgumentParser(
        description="Project PEP 621 project metadata into an existing codebase OKF bundle."
    )
    parser.add_argument("source", type=Path, help="Python project/source root")
    parser.add_argument("bundle", type=Path, help="existing generated codebase OKF bundle")
    return parser


def main(argv: list[str] | None = None) -> int:
    """Project manifest declarations without claiming installation or runtime use."""
    args = build_parser().parse_args(argv)
    source = args.source.resolve()
    root = args.bundle.resolve()
    snapshot: dict[str, tuple[bool, dict[Path, bytes]]] | None = None
    try:
        if not source.is_dir():
            _fail(f"source is not a directory: {source}")
        if not root.is_dir():
            _fail(f"bundle is not a directory: {root}")
        before = validate_path(root)
        if not before.is_conformant:
            _fail("bundle must be conformant before manifest projection")
        snapshot = _snapshot_metadata_dirs(root)
        projects, dependencies, groups = _write_projection(source, root)
        after = validate_path(root)
        if not after.is_conformant:
            _fail("bundle is not conformant after manifest projection")
    except (OSError, ValueError) as exc:
        if snapshot is not None:
            _restore_metadata_dirs(root, snapshot)
        print(f"error: {exc}", file=sys.stderr)
        return 2

    print(
        json.dumps(
            {
                "manifest": MANIFEST_NAME if projects else None,
                "projects": projects,
                "dependencies": dependencies,
                "dependency_groups": groups,
                "concepts": projects + dependencies,
                "conformant": True,
            },
            ensure_ascii=False,
            sort_keys=True,
        )
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
