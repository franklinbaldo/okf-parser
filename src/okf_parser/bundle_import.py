"""Import any DuckDB-readable source (CSV, Parquet, (ND)JSON) into an OKF bundle.

The binary does it (``__import``, ``okf-db/src/import.rs``): every row becomes
``<type slug>/<id slug>.md`` with ``type`` and every non-null column as text.
A dry run returns a ``preview_token`` bound to the source rows and to every
destination; a write that passes it back fails closed if either changed.
Existing destinations are skipped, verified (``verify-identical``: the same
parsed document matches, any other conflicts and blocks the import) or, with
``overwrite``, replaced.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Literal, Self

from pydantic import BaseModel, ConfigDict, JsonValue, model_validator

from okf_parser.rust_core import native_result


class BundleImportError(ValueError):
    """Raised when a source cannot be read or conflicts with import identity."""


type ImportConflictPolicy = Literal["skip", "verify-identical"]


@dataclass(frozen=True, slots=True)
class _SkipConflict:
    overwrite: Literal[False] = False
    on_conflict: Literal["skip"] = "skip"


@dataclass(frozen=True, slots=True)
class _VerifyIdenticalConflict:
    overwrite: Literal[False] = False
    on_conflict: Literal["verify-identical"] = "verify-identical"


@dataclass(frozen=True, slots=True)
class _OverwriteConflict:
    overwrite: Literal[True] = True
    on_conflict: Literal["skip"] = "skip"


type _ConflictMode = _SkipConflict | _VerifyIdenticalConflict | _OverwriteConflict


@dataclass(frozen=True, slots=True)
class _DryRun:
    pass


@dataclass(frozen=True, slots=True)
class _Commit:
    expected_preview_token: str | None = None


type _WriteMode = _DryRun | _Commit


def _resolve_conflict_mode(
    *,
    overwrite: bool,
    on_conflict: ImportConflictPolicy,
) -> _ConflictMode:
    if overwrite and on_conflict == "verify-identical":
        msg = "overwrite and on_conflict='verify-identical' are mutually exclusive"
        raise BundleImportError(msg)
    if overwrite:
        return _OverwriteConflict()
    match on_conflict:
        case "skip":
            return _SkipConflict()
        case "verify-identical":
            return _VerifyIdenticalConflict()
        case _:
            msg = f"unsupported conflict policy: {on_conflict!r}"
            raise BundleImportError(msg)


def _resolve_write_mode(
    *,
    write: bool,
    expected_preview_token: str | None,
) -> _WriteMode:
    if write:
        return _Commit(expected_preview_token=expected_preview_token)
    if expected_preview_token is not None:
        msg = "expected_preview_token requires write=true"
        raise BundleImportError(msg)
    return _DryRun()


class _ImportRequest(BaseModel):
    """The ``__import`` request the binary validates."""

    model_config = ConfigDict(frozen=True)

    source: str
    path: str
    concept_type: str
    id_column: str | None
    write: bool
    overwrite: bool
    on_conflict: ImportConflictPolicy
    expected_preview_token: str | None


class _ImportReport(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    created: tuple[str, ...]
    would_create: tuple[str, ...]
    skipped_existing: tuple[str, ...]
    matched_existing: tuple[str, ...]
    conflicting_existing: tuple[str, ...]
    duplicate_ids: tuple[str, ...]
    preview_token: str
    written: bool

    @model_validator(mode="after")
    def _validate_invariants(self) -> Self:
        if self.written and (self.would_create or self.conflicting_existing or self.duplicate_ids):
            msg = (
                "ImportReport cannot be written with pending or blocking paths "
                "(would_create/conflicting_existing/duplicate_ids)"
            )
            raise ValueError(msg)
        if (self.duplicate_ids or self.conflicting_existing) and (self.written or self.created):
            msg = "ImportReport cannot create or write when blocked by duplicates or conflicts"
            raise ValueError(msg)
        return self


def import_bundle(
    source: str,
    path: str,
    concept_type: str,
    *,
    id_column: str | None = None,
    write: bool = False,
    overwrite: bool = False,
    on_conflict: ImportConflictPolicy = "skip",
    expected_preview_token: str | None = None,
) -> dict[str, JsonValue]:
    """Materialize every row of a DuckDB-readable source as one concept document.

    Dry-run by default: ``write=False`` only reports what would be created.
    """
    conflict_mode = _resolve_conflict_mode(overwrite=overwrite, on_conflict=on_conflict)
    write_mode = _resolve_write_mode(
        write=write,
        expected_preview_token=expected_preview_token,
    )
    match write_mode:
        case _DryRun():
            req_write = False
            token = None
        case _Commit(expected_preview_token=token):
            req_write = True
    result = native_result(
        "__import",
        _ImportRequest(
            source=source,
            path=path,
            concept_type=concept_type,
            id_column=id_column,
            write=req_write,
            overwrite=conflict_mode.overwrite,
            on_conflict=conflict_mode.on_conflict,
            expected_preview_token=token,
        ),
        {"request": BundleImportError},
    )
    _ImportReport.model_validate(result)
    return dict(result)
