"""Offline bundle search (RFC 0016 phase 1): ``Bundle.search()``.

The binary answers it (``__search``) over the snapshot the ``Bundle`` holds:
every non-blank body line is a passage, ``lexical`` ranks passages with a
deterministic BM25 scorer over case-folded words and ``literal`` keeps those
containing the case-folded query. ``compact`` and ``score`` answer TSV rows,
``full`` a mapping with each hit's provenance.
"""

from __future__ import annotations

from typing import TYPE_CHECKING, Literal, Self, overload

from pydantic import BaseModel, ConfigDict, JsonValue, model_validator

from okf_parser.rust_core import native_result
from okf_parser.sql import bundle_records

if TYPE_CHECKING:
    from pathlib import Path

    from okf_parser.bundle import Bundle

type SearchMode = Literal["lexical", "literal"]
type SearchDetail = Literal["compact", "score", "full"]


class SearchError(ValueError):
    """Raised when a search request violates the RFC 0016 contract."""


class _SearchRequest(BaseModel):
    """The ``__search`` request the binary validates."""

    model_config = ConfigDict(frozen=True)

    bundle: dict[str, JsonValue]
    query: str
    mode: SearchMode
    limit: int
    context: int
    concept_type: str | None
    path_glob: str | None
    detail: SearchDetail
    profile: str | None


class _TsvSearchResult(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    rows: str


class _FullSearchHit(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    rank: int
    score: float
    concept_id: str
    concept_type: str
    path: str
    location: str
    body_start_line: int
    body_end_line: int
    source_digest: str
    text: str

    @model_validator(mode="after")
    def _validate_coordinates(self) -> Self:
        if self.rank < 1:
            msg = "search hit rank must be at least 1"
            raise ValueError(msg)
        if self.body_start_line < 1:
            msg = "search hit body_start_line must be at least 1"
            raise ValueError(msg)
        if self.body_end_line < self.body_start_line:
            msg = "search hit body_end_line must be >= body_start_line"
            raise ValueError(msg)
        return self


class _FullSearchResult(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    query: str
    mode: SearchMode
    profile: str | None = None
    results: tuple[_FullSearchHit, ...]
    diagnostics: dict[str, JsonValue]


_SEARCH_MODES: dict[str, SearchMode] = {
    "lexical": "lexical",
    "literal": "literal",
}
_UNCONFIGURED_SEARCH_MODES: dict[str, str] = {
    "vector": "vector retrieval is not configured",
    "hybrid": "hybrid retrieval is not configured",
}
_SEARCH_DETAILS: dict[str, SearchDetail] = {
    "compact": "compact",
    "score": "score",
    "full": "full",
}


def _validate_mode(mode: str) -> SearchMode:
    unconfigured = _UNCONFIGURED_SEARCH_MODES.get(mode)
    if unconfigured is not None:
        raise SearchError(unconfigured)
    validated = _SEARCH_MODES.get(mode)
    if validated is None:
        msg = f"unsupported search mode: {mode}"
        raise SearchError(msg)
    return validated


def _validate_detail(detail: str) -> SearchDetail:
    validated = _SEARCH_DETAILS.get(detail)
    if validated is None:
        msg = f"unsupported search detail: {detail}"
        raise SearchError(msg)
    return validated


def _validate_search_request(  # noqa: PLR0913 - mirrors search_bundle contract.
    *,
    query: str,
    mode: str,
    limit: int,
    context: int,
    detail: str,
    profile: str | None,
) -> tuple[SearchMode, SearchDetail]:
    if not query.strip():
        msg = "query must not be empty"
        raise SearchError(msg)
    if isinstance(limit, bool) or limit < 1:
        msg = "limit must be at least 1"
        raise SearchError(msg)
    if isinstance(context, bool) or context < 0:
        msg = "context must be non-negative"
        raise SearchError(msg)
    validated_mode = _validate_mode(mode)
    validated_detail = _validate_detail(detail)
    if profile is not None:
        msg = f"profile is not configured: {profile}"
        raise SearchError(msg)
    return validated_mode, validated_detail


@overload
def search_bundle(
    bundle: Bundle,
    query: str,
    *,
    mode: SearchMode | str = "lexical",
    limit: int = 10,
    context: int = 0,
    concept_type: str | None = None,
    path_glob: str | None = None,
    detail: Literal["compact", "score"] = "compact",
    profile: str | None = None,
    executable: Path | None = None,
) -> str: ...


@overload
def search_bundle(
    bundle: Bundle,
    query: str,
    *,
    mode: SearchMode | str = "lexical",
    limit: int = 10,
    context: int = 0,
    concept_type: str | None = None,
    path_glob: str | None = None,
    detail: Literal["full"],
    profile: str | None = None,
    executable: Path | None = None,
) -> dict[str, object]: ...


@overload
def search_bundle(
    bundle: Bundle,
    query: str,
    *,
    mode: SearchMode | str = "lexical",
    limit: int = 10,
    context: int = 0,
    concept_type: str | None = None,
    path_glob: str | None = None,
    detail: str,
    profile: str | None = None,
    executable: Path | None = None,
) -> str | dict[str, object]: ...


def search_bundle(  # noqa: PLR0913 - the RFC 0016 request is intentionally flat.
    bundle: Bundle,
    query: str,
    *,
    mode: SearchMode | str = "lexical",
    limit: int = 10,
    context: int = 0,
    concept_type: str | None = None,
    path_glob: str | None = None,
    detail: SearchDetail | str = "compact",
    profile: str | None = None,
    executable: Path | None = None,
) -> str | dict[str, object]:
    """Search one already-loaded bundle without filesystem or network access."""
    validated_mode, validated_detail = _validate_search_request(
        query=query,
        mode=mode,
        limit=limit,
        context=context,
        detail=detail,
        profile=profile,
    )
    result = native_result(
        "__search",
        _SearchRequest(
            bundle=dict(bundle_records(bundle)),
            query=query,
            mode=validated_mode,
            limit=limit,
            context=context,
            concept_type=concept_type,
            path_glob=path_glob,
            detail=validated_detail,
            profile=profile,
        ),
        {"request": SearchError},
        executable=executable,
    )
    if validated_detail in {"compact", "score"}:
        return _TsvSearchResult.model_validate(result).rows
    _FullSearchResult.model_validate(result)
    return dict(result)
