# ruff: noqa: INP001
"""Shared vocabulary, status enums, type specs, and frontmatter helpers for codebase-to-OKF."""

from __future__ import annotations

import json
from enum import StrEnum
from typing import TYPE_CHECKING, Any

from okf_parser import load_bundle
from okf_parser.parser import DocumentParseError, is_reserved_document, parse_document_text

if TYPE_CHECKING:
    from pathlib import Path

SPEC_TEMPLATE = "docs/types/{slug}.md"
GENERATED_BY = "codebase-to-okf"
RESOLUTION_TYPE = "CodeImportResolution"
RESOLUTION_METHOD = "projected-module-prefix-v1"


class ResolutionStatus(StrEnum):
    """Canonical epistemic resolution status values across codebase-to-OKF concepts."""

    SYNTACTIC_UNRESOLVED = "syntactic-unresolved"
    MANIFEST_DECLARED = "manifest-declared"
    SOURCE_TREE_PARTIAL = "source-tree-partial"
    SOURCE_TREE_RESOLVED = "source-tree-resolved"


TYPE_SPECS: dict[str, tuple[str, str]] = {
    "CodeModule": (
        "A Python source module projected as derived OKF knowledge",
        """A `CodeModule` represents one parsed Python source file. It records syntax-grounded
module identity and source provenance; it does not claim import resolution or runtime behavior.

## Frontmatter

- `type` — always `CodeModule`.
- `title` — source-relative module path.
- `language` — `python` for this recipe.
- `module` — dotted Python module name derived from the source path.
- `source_path` — source-relative path; never an absolute machine path.
- `generated_by` — producer identity, currently `codebase-to-okf`.
""",
    ),
    "CodeClass": (
        "A Python class definition projected from syntax with source provenance",
        """A `CodeClass` represents one Python class definition observed in source syntax. It
preserves compact facts useful for navigation without asserting runtime type resolution.

## Frontmatter

- `type` — always `CodeClass`.
- `title` — source-qualified symbol name.
- `language`, `source_path`, `generated_by` — producer and provenance fields.
- `name` — lexical class name.
- `qualname` — lexical qualified name inside the source module.
- `line_start`, `line_end` — source line range, stored as scalar strings.
- `signature` — compact class declaration text.
- `decorators` — optional syntax-level decorator expressions.
- `bases` — optional syntax-level base expressions; these are not resolved types.
- `fields` — optional names of direct class-body assignments.
- `parent_qualname`, `parent_line_start`, `parent_symbol` — optional immediate lexical parent
  identity and generated concept path; the line component disambiguates same-name redefinitions.
- `child_qualnames`, `child_symbols` — optional immediate lexical children in source order.

Lexical containment is syntax evidence. It does not assert inheritance ownership, descriptor
binding, runtime reachability, or dispatch.
""",
    ),
    "CodeFunction": (
        "A Python function definition outside immediate class scope",
        """A `CodeFunction` represents a Python function definition whose immediate lexical
parent is not a class. Nested functions remain functions and retain lexical provenance.

## Frontmatter

- `type` — always `CodeFunction`.
- `title`, `name`, `qualname` — symbol identity fields.
- `language`, `source_path`, `generated_by` — producer and provenance fields.
- `line_start`, `line_end` — source line range, stored as scalar strings.
- `signature` — deterministic syntax-derived function signature.
- `parameters` — optional rendered parameter fragments.
- `return_annotation` — optional syntax-derived return annotation.
- `decorators` — optional syntax-level decorators.
- `calls_raw` — optional call expressions observed directly in the function body; these are not
  resolved dispatch edges.
- `parent_qualname`, `parent_line_start`, `parent_symbol` — optional immediate lexical parent
  identity and generated concept path; the line component disambiguates same-name redefinitions.
- `child_qualnames`, `child_symbols` — optional immediate lexical children in source order.

Containment is immediate and lexical only; it is not a runtime ownership or reachability claim.
""",
    ),
    "CodeMethod": (
        "A Python function definition whose immediate lexical parent is a class",
        """A `CodeMethod` represents a Python function definition directly inside class scope.
The classification is lexical and does not attempt descriptor or runtime dispatch analysis.

## Frontmatter

- `type` — always `CodeMethod`.
- `title`, `name`, `qualname` — symbol identity fields.
- `language`, `source_path`, `generated_by` — producer and provenance fields.
- `line_start`, `line_end` — source line range, stored as scalar strings.
- `signature` — deterministic syntax-derived method signature.
- `parameters` — optional rendered parameter fragments.
- `return_annotation` — optional syntax-derived return annotation.
- `decorators` — optional syntax-level decorators such as `staticmethod`.
- `calls_raw` — optional call expressions observed directly in the method body; these are not
  resolved dispatch edges.
- `parent_qualname`, `parent_line_start`, `parent_symbol` — optional immediate lexical parent
  identity and generated concept path; the line component disambiguates same-name redefinitions.
- `child_qualnames`, `child_symbols` — optional immediate lexical children in source order.

Containment is immediate and lexical only; it does not strengthen method dispatch semantics.
""",
    ),
    "CodeImport": (
        "A syntax-level Python import observation with unresolved semantics",
        """A `CodeImport` represents one Python import statement as source evidence. It
intentionally does not claim that a module, symbol, environment, or import hook resolved
successfully.

## Frontmatter

- `type` — always `CodeImport`.
- `title` — compact display form of the observed targets.
- `language`, `source_path`, `generated_by` — producer and provenance fields.
- `targets` — syntax-derived imported names.
- `line_start`, `line_end` — source line range, stored as scalar strings.
- `resolution` — currently `syntactic-unresolved`.
""",
    ),
    "CodeCall": (
        "A syntax-level Python call observation attributed to a lexical caller",
        """A `CodeCall` records one call expression observed inside a lexical callable. It is
evidence about syntax, not a resolved runtime dispatch edge.

## Frontmatter

- `type` — always `CodeCall`.
- `title` — caller and observed expression for display.
- `language`, `source_path`, `generated_by` — producer and provenance fields.
- `caller` — lexical caller qualified name.
- `caller_line_start` — line identifying the caller definition when same-name redefinitions exist.
- `callee` — final syntax-level callee name or expression text.
- `expression` — syntax-derived callable expression.
- `line_start`, `line_end` — source line range, stored as scalar strings.
- `resolution` — currently `syntactic-unresolved`.
- `candidate_targets` — optional name-matched navigation candidates; never authoritative dispatch
  claims.
""",
    ),
    "CodeProject": (
        "A Python project declaration observed in standard pyproject metadata",
        """A `CodeProject` represents the authored PEP 621 `[project]` table from
`pyproject.toml`. It records manifest evidence rather than the state of an installed environment.

## Frontmatter

- `type` — always `CodeProject`.
- `title`, `name` — the declared project name, or a deterministic fallback when absent.
- `ecosystem` — `python` for this recipe.
- `manifest_path` — currently `pyproject.toml`.
- `version`, `description`, `requires_python` — optional authored PEP 621 fields.
- `dynamic_fields` — optional fields declared dynamic by the project metadata.
- `dependency_groups` — optional groups that contain authored dependency declarations.
- `generated_by` — producer identity, currently `codebase-to-okf`.

A `CodeProject` does not claim that a wheel was built, a package was installed, or an environment
matches the manifest.
""",
    ),
    "CodeDependency": (
        "A PEP 508 dependency declaration preserved from Python project metadata",
        """A `CodeDependency` represents one authored requirement string from PEP 621 runtime or
optional dependencies. It preserves the original declaration and parsed navigation fields without
claiming installation or use.

## Frontmatter

- `type` — always `CodeDependency`.
- `title` — dependency name and declaration group.
- `ecosystem` — `python` for this recipe.
- `manifest_path` — currently `pyproject.toml`.
- `project`, `project_concept` — declaring project identity and generated project concept path.
- `group` — `runtime` or `optional:<name>`.
- `declaration` — the authored PEP 508 requirement string.
- `dependency_name` — parsed distribution name.
- `extras`, `specifier`, `marker`, `url` — optional parsed PEP 508 components.
- `resolution` — `manifest-declared`; this is a declaration status, not package resolution.
- `generated_by` — producer identity, currently `codebase-to-okf`.

Manifest declaration does not prove installation, source import, reachability, or runtime use.
""",
    ),
    RESOLUTION_TYPE: (
        "A conservative source-tree mapping from a syntax-level import to projected modules",
        f"""A `CodeImportResolution` is a derived claim about an existing `CodeImport` observation.
It records only module identities that can be mapped uniquely inside the projected source tree.

## Frontmatter

- `type` — always `CodeImportResolution`.
- `source_import` — path of the immutable syntax-level `CodeImport` observation.
- `source_path` — source-relative file containing that import.
- `targets` — original syntax-derived import targets.
- `resolved_modules` — projected module names matched uniquely by the resolver.
- `unresolved_targets` — optional targets without a unique projected-module match.
- `resolution` — `source-tree-resolved` or `source-tree-partial`.
- `resolution_method` — currently `{RESOLUTION_METHOD}`.

Source-tree resolution is not a claim about runtime import selection, import hooks, symbol
binding, or call dispatch.
""",
    ),
    "Spec": (
        "A document that describes one producer-defined concept type",
        """A `Spec` document records the intended meaning and frontmatter contract of one concept
type. The expected path is derived from the type name through the configured specification
template rather than declared in each concept.

## Frontmatter

- `type` — always `Spec`.
- `title` — the type documented by this specification.
- `description` — concise statement of that type's meaning.

The generated codebase bundle uses `docs/types/{slug}.md`. A spec documents intent; it does not by
itself prove semantic resolution of source-language behavior.
""",
    ),
}


def render_spec(concept_type: str) -> str:
    """Render an authored `Spec` document for one known codebase-to-OKF concept type."""
    description, body = TYPE_SPECS[concept_type]
    return (
        "---\n"
        "type: Spec\n"
        f"title: {concept_type}\n"
        f"description: {description}\n"
        "---\n\n"
        f"# {concept_type}\n\n"
        f"{body.rstrip()}\n"
    )


def extract_frontmatter(text: str) -> tuple[str, str] | None:
    """Extract raw frontmatter and body using line-based YAML frontmatter delimiters."""
    lines = text.splitlines()
    if not lines or lines[0].rstrip() != "---":
        return None
    for index in range(1, len(lines)):
        if lines[index].rstrip() in {"---", "..."}:
            return "\n".join(lines[1:index]), "\n".join(lines[index + 1 :])
    return None


def parse_json_frontmatter(path: Path) -> dict[str, object] | None:
    """Read a concept file and return its JSON frontmatter dict, or None if invalid."""
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        return None
    extracted = extract_frontmatter(text)
    if extracted is None:
        return None
    raw_frontmatter, _ = extracted
    try:
        fields = json.loads(raw_frontmatter)
    except json.JSONDecodeError:
        return None
    if not isinstance(fields, dict):
        return None
    return fields


def is_own_generated_concept(path: Path, expected_type: str) -> bool:
    """Return whether a Markdown file is a generated concept owned by this skill."""
    fields = parse_json_frontmatter(path)
    if fields is None:
        return False
    return fields.get("type") == expected_type and fields.get("generated_by") == GENERATED_BY


def load_concept_rows(bundle_path: Path) -> list[dict[str, Any]]:
    """Load concepts from a conformant bundle with canonical fields taking precedence."""
    bundle = load_bundle(bundle_path)
    if not bundle.is_conformant:
        msg = "bundle is not conformant"
        raise ValueError(msg)
    result: list[dict[str, Any]] = []
    for record in bundle.concepts:
        row = record.model_dump()
        frontmatter = json.loads(row["frontmatter_json"])
        if not isinstance(frontmatter, dict):
            msg = f"concept frontmatter must be a JSON object: {row['path']}"
            raise TypeError(msg)
        result.append(
            {
                **frontmatter,
                "path": row["path"],
                "type": row["concept_type"],
                "title": row["title"],
                "body": row["body"],
            }
        )
    return result


def _has_unauthored_todo(body: str) -> bool:
    fence_char: str | None = None
    fence_len = 0
    for line in body.splitlines():
        stripped = line.lstrip()
        if fence_char is not None:
            close_len = len(stripped) - len(stripped.lstrip(fence_char))
            if close_len >= fence_len and stripped[close_len:].strip() == "":
                fence_char = None
                fence_len = 0
            continue
        if stripped.startswith(("```", "~~~")):
            ch = stripped[0]
            fence_char = ch
            fence_len = len(stripped) - len(stripped.lstrip(ch))
            continue
        if line.strip().startswith("TODO:"):
            return True
    return False


def is_unauthored_spec_stub(path: Path) -> bool:
    """Return whether a type-spec file lacks authored metadata or still holds a TODO stub."""
    if is_reserved_document(path):
        return False
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError):
        return False
    try:
        parsed = parse_document_text(path, text)
    except DocumentParseError:
        return False
    if parsed.frontmatter.get("type") != "Spec":
        return False
    if _has_unauthored_todo(parsed.body):
        return True
    title = parsed.frontmatter.get("title")
    description = parsed.frontmatter.get("description")
    return not (isinstance(title, str) and title.strip()) or not (
        isinstance(description, str) and description.strip()
    )
