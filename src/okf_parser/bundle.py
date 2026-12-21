"""Load an OKF bundle through the native binary and validate its structure.

Ingestion is the binary's job (RFC 0024): ``load_bundle`` asks it for the
bundle's records and holds them as immutable, typed tuples.
"""

from __future__ import annotations

import warnings
from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING, Literal, Self, overload

from pydantic import BaseModel, ConfigDict, model_validator

from okf_parser.graph import BundleGraph, GraphEdge, GraphNode, GraphSummary
from okf_parser.models import (
    ConceptRecord,
    LinkRecord,
    ReservedRecord,
    Severity,
    ValidationReport,
    Violation,
)
from okf_parser.relational_schema import RelationalSchemaError
from okf_parser.rust_core import (
    BundleRecords,
    native_binary,
    native_result,
    normalize_exclude,
    rust_load_bundle,
)
from okf_parser.search import search_bundle
from okf_parser.sql import query_bundle
from okf_parser.type_specs import SpecTemplateError

if TYPE_CHECKING:
    import os
    from collections.abc import Iterable, Sequence

    import networkx as nx

    from okf_parser.search import SearchDetail, SearchMode
    from okf_parser.sql import SqlResult


def _ordered(diagnostics: Iterable[Violation]) -> list[Violation]:
    """Order diagnostics deterministically by path, severity, code and message."""
    return sorted(
        diagnostics,
        key=lambda item: (item.path, item.severity.value, item.code, item.message),
    )


@dataclass(frozen=True, slots=True)
class Bundle:
    """An immutable view of one OKF bundle, as the native engine loaded it.

    Deliberately not a Pydantic model: ``validate`` would collide with
    ``BaseModel.validate``. Its fields are validated models already.
    """

    root: Path
    concepts: tuple[ConceptRecord, ...]
    reserved: tuple[ReservedRecord, ...]
    links: tuple[LinkRecord, ...]
    diagnostics: tuple[Violation, ...]
    markdown_count: int
    graph_summary: GraphSummary
    _rust_core: Path | None = field(default=None, repr=False, compare=False)

    def validate(self) -> list[Violation]:
        """Return deterministic diagnostics ordered by path, severity, and code."""
        return _ordered(self.diagnostics)

    @property
    def concept_types(self) -> set[str]:
        """Every producer-defined type observed in the bundle."""
        return {concept.concept_type for concept in self.concepts if concept.concept_type}

    def sql(
        self,
        query: str,
        *,
        spec_template: str | None = None,
        limit: int | None = None,
    ) -> SqlResult:
        """Run one read-only SQL query over this bundle.

        The tables are the ones ``okf-parser duckdb`` exports, built from this
        snapshot: ``concepts``, ``links``, ``reserved`` and ``diagnostics``
        and, with ``spec_template``, one table per declared type (RFC 0006) in
        ``okf_types``; all are on the search path. The query cannot read
        files, reach the network or change settings. Values come back as
        Python values by their DuckDB type (``Decimal``, ``date``, ...).
        """
        return query_bundle(
            self,
            query,
            spec_template=spec_template,
            limit=limit,
            executable=self._rust_core,
        )

    @overload
    def search(
        self,
        query: str,
        *,
        mode: SearchMode = "lexical",
        limit: int = 10,
        context: int = 0,
        concept_type: str | None = None,
        path_glob: str | None = None,
        detail: Literal["compact", "score"] = "compact",
    ) -> str: ...

    @overload
    def search(
        self,
        query: str,
        *,
        mode: SearchMode = "lexical",
        limit: int = 10,
        context: int = 0,
        concept_type: str | None = None,
        path_glob: str | None = None,
        detail: Literal["full"],
    ) -> dict[str, object]: ...

    @overload
    def search(
        self,
        query: str,
        *,
        mode: SearchMode = "lexical",
        limit: int = 10,
        context: int = 0,
        concept_type: str | None = None,
        path_glob: str | None = None,
        detail: str,
    ) -> str | dict[str, object]: ...

    def search(  # noqa: PLR0913 - the RFC 0016 request is intentionally flat.
        self,
        query: str,
        *,
        mode: SearchMode = "lexical",
        limit: int = 10,
        context: int = 0,
        concept_type: str | None = None,
        path_glob: str | None = None,
        detail: SearchDetail | str = "compact",
    ) -> str | dict[str, object]:
        """Search this bundle's body lines (RFC 0016), offline.

        ``lexical`` ranks passages (non-blank body lines) with BM25 over
        case-folded words; ``literal`` keeps those containing the query.
        ``compact`` answers ``location<TAB>snippet`` rows (``score`` adds a
        score column); ``full`` answers a mapping with each hit's concept,
        body lines and source digest. ``context`` widens each hit by whole
        body lines after the ``limit`` best are chosen.
        """
        return search_bundle(
            self,
            query,
            mode=mode,
            limit=limit,
            context=context,
            concept_type=concept_type,
            path_glob=path_glob,
            detail=detail,
            executable=self._rust_core,
        )

    @property
    def is_conformant(self) -> bool:
        """Whether the bundle has no normative errors."""
        return not any(item.severity is Severity.ERROR for item in self.diagnostics)

    def graph(self) -> BundleGraph:
        """Project concepts and resolved Markdown links into a directed multigraph."""
        nodes = (
            GraphNode(
                concept_id=concept.concept_id,
                path=concept.path,
                type=concept.concept_type,
                title=concept.title,
            )
            for concept in self.concepts
        )
        edges = (
            GraphEdge(
                source_id=link.source_id,
                target_id=link.target_id,
                raw_target=link.raw_target,
                origin=link.origin,
            )
            for link in self.links
            if link.target_id is not None
        )
        return BundleGraph.from_records(self.root, nodes, edges, self.graph_summary)

    def to_networkx(self) -> nx.MultiDiGraph:
        """Deprecated alias of ``bundle.graph().to_networkx()``."""
        warnings.warn(
            "Bundle.to_networkx() is deprecated; use bundle.graph().to_networkx()",
            DeprecationWarning,
            stacklevel=2,
        )
        return self.graph().to_networkx()


def load_bundle(
    root: str | os.PathLike[str],
    exclude: Sequence[str] = (),
    *,
    rust_core: Path | None = None,
) -> Bundle:
    """Load a bundle through the native binary.

    Exclusions come from the bundle's ``.okfignore`` and from ``exclude``,
    which a caller supplies for a one-off run. ``rust_core`` pins a specific
    binary; by default the one installed with this package is used.
    """
    patterns = normalize_exclude(exclude)
    root = Path(root).resolve()
    if not root.is_dir():
        msg = f"bundle root is not a directory: {root}"
        raise NotADirectoryError(msg)
    return _bundle(rust_load_bundle(root, native_binary(rust_core), patterns), rust_core=rust_core)


def _bundle(loaded: BundleRecords, *, rust_core: Path | None = None) -> Bundle:
    return Bundle(
        root=Path(loaded.root),
        concepts=loaded.concepts,
        reserved=loaded.reserved,
        links=loaded.links,
        diagnostics=loaded.diagnostics,
        markdown_count=loaded.markdown_count,
        graph_summary=loaded.graph,
        _rust_core=rust_core,
    )


class Classification(BaseModel):
    """How each candidate Markdown file participated in a check."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    concepts: tuple[str, ...]
    reserved: tuple[str, ...]
    ignored: tuple[str, ...]
    invalid_or_untyped: tuple[str, ...]


class CheckReport(BaseModel):
    """The native check report (``okf-engine/src/check.rs``)."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    root: Path
    conformant: bool
    markdown_count: int
    concept_count: int
    reserved_count: int
    diagnostics: tuple[Violation, ...]
    classification: Classification | None = None

    @model_validator(mode="after")
    def _validate_conformant(self) -> Self:
        if self.markdown_count < 0 or self.concept_count < 0 or self.reserved_count < 0:
            msg = "CheckReport counts must be non-negative"
            raise ValueError(msg)
        expected = not any(item.severity is Severity.ERROR for item in self.diagnostics)
        if self.conformant != expected:
            msg = f"CheckReport.conformant ({self.conformant}) contradicts diagnostics"
            raise ValueError(msg)
        return self


@dataclass(frozen=True, slots=True)
class _DisabledSpec:
    pass


@dataclass(frozen=True, slots=True)
class _AdvisorySpec:
    template: str


@dataclass(frozen=True, slots=True)
class _NormativeSpec:
    template: str


type _SpecPolicy = _DisabledSpec | _AdvisorySpec | _NormativeSpec


def _resolve_spec_policy(require_spec: str | None, *, normative_spec: bool) -> _SpecPolicy:
    if require_spec is None:
        if normative_spec:
            msg = "normative_spec=True requires require_spec"
            raise ValueError(msg)
        return _DisabledSpec()
    if normative_spec:
        return _NormativeSpec(template=require_spec)
    return _AdvisorySpec(template=require_spec)


class _CheckRequest(BaseModel):
    """The ``__check`` request the binary validates."""

    model_config = ConfigDict(frozen=True)

    path: str
    exclude: list[str]
    require_spec: str | None
    normative_spec: bool
    classify: bool
    relational_schema: str | None


def check_report(  # noqa: PLR0913 -- the independent public check options.
    path: str | os.PathLike[str],
    exclude: Sequence[str] = (),
    require_spec: str | None = None,
    *,
    normative_spec: bool = False,
    classify: bool = False,
    relational_schema: Path | None = None,
) -> CheckReport:
    """Check a bundle natively.

    Diagnostics, spec rules and classification and, with
    ``relational_schema`` (relative to the bundle root), declared keys.
    """
    patterns = normalize_exclude(exclude)
    policy = _resolve_spec_policy(require_spec, normative_spec=normative_spec)
    match policy:
        case _DisabledSpec():
            req_spec = None
            req_normative = False
        case _AdvisorySpec(template=req_spec):
            req_normative = False
        case _NormativeSpec(template=req_spec):
            req_normative = True
    root = Path(path).resolve()
    if not root.is_dir():
        msg = f"bundle root is not a directory: {root}"
        raise NotADirectoryError(msg)
    result = native_result(
        "__check",
        _CheckRequest(
            path=str(root),
            exclude=list(patterns),
            require_spec=req_spec,
            normative_spec=req_normative,
            classify=classify,
            relational_schema=None if relational_schema is None else str(relational_schema),
        ),
        {"spec_template": SpecTemplateError, "relational_schema": RelationalSchemaError},
    )
    return CheckReport.model_validate(result)


def validate_path(
    path: str | os.PathLike[str],
    exclude: Sequence[str] = (),
    require_spec: str | None = None,
    *,
    normative_spec: bool = False,
    relational_schema: Path | None = None,
) -> ValidationReport:
    """Validate every Markdown file recursively below a path as OKF v0.2.

    ``require_spec`` adds the optional rule that every producer-defined type in
    use has a specification document at the path its template derives;
    ``relational_schema`` (relative to the bundle root, or absolute) checks the
    keys and references a trusted SQL file declares.
    """
    report = check_report(
        path,
        exclude,
        require_spec,
        normative_spec=normative_spec,
        relational_schema=relational_schema,
    )
    return ValidationReport(
        root=report.root,
        markdown_count=report.markdown_count,
        concept_count=report.concept_count,
        reserved_count=report.reserved_count,
        violations=report.diagnostics,
    )
