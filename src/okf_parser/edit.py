"""Conflict-safe single-concept Markdown-body editing.

Frontmatter mutation stays with :mod:`okf_parser.apply`. This fills the
orthogonal gap a document editor needs: replacing one concept's Markdown body
without exposing arbitrary filesystem writes. The native binary does the work
(``okf-engine/src/write.rs``): it snapshots the bundle, stages and validates a
candidate, rechecks freshness and only then replaces the file.
"""

from __future__ import annotations

from pathlib import Path
from typing import TYPE_CHECKING, Self

from pydantic import BaseModel, ConfigDict, model_validator

from okf_parser.rust_core import native_result, normalize_exclude

if TYPE_CHECKING:
    from collections.abc import Sequence

    from pydantic import JsonValue


class EditError(ValueError):
    """Raised when a single-concept edit request is structurally invalid."""


class _EditRequest(BaseModel):
    """The ``__edit`` request the binary validates."""

    model_config = ConfigDict(frozen=True)

    path: str
    concept_id: str
    body: str
    expected_source_digest: str
    exclude: list[str]
    write: bool


class _ValidationItem(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    code: str
    path: str
    message: str


class _EditReport(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    concept_id: str
    path: str
    source_digest: str
    candidate_source_digest: str
    candidate_parsed_digest: str
    changed: bool
    succeeded: bool
    written: bool
    validation: tuple[_ValidationItem, ...]
    conflict_paths: tuple[str, ...]
    error: str | None = None

    @model_validator(mode="after")
    def _validate_invariants(self) -> Self:
        if self.written and (
            not self.succeeded
            or not self.changed
            or self.error is not None
            or self.validation
            or self.conflict_paths
        ):
            msg = (
                "EditReport cannot be written unless succeeded and changed "
                "without error/validation/conflicts"
            )
            raise ValueError(msg)
        if self.succeeded and self.error is not None:
            msg = "EditReport cannot report an error when succeeded is true"
            raise ValueError(msg)
        if not self.succeeded and self.error is None:
            msg = "EditReport must report an error when succeeded is false"
            raise ValueError(msg)
        return self


def _edit_concept(  # noqa: PLR0913 -- independent edit safety inputs.
    path: str,
    concept_id: str,
    body: str,
    expected_source_digest: str,
    *,
    write: bool,
    exclude: Sequence[str],
) -> dict[str, JsonValue]:
    try:
        body.encode("utf-8")
    except UnicodeEncodeError as exc:
        msg = "body must be valid UTF-8 text"
        raise EditError(msg) from exc
    result = native_result(
        "__edit",
        _EditRequest(
            path=str(Path(path)),
            concept_id=concept_id,
            body=body,
            expected_source_digest=expected_source_digest,
            exclude=list(normalize_exclude(exclude)),
            write=write,
        ),
        {"request": EditError},
    )
    _EditReport.model_validate(result)
    return dict(result)


def preview_concept_edit(
    path: str,
    concept_id: str,
    body: str,
    expected_source_digest: str,
    *,
    exclude: Sequence[str] = (),
) -> dict[str, JsonValue]:
    """Preview one body replacement without touching the live bundle."""
    return _edit_concept(
        path,
        concept_id,
        body,
        expected_source_digest,
        write=False,
        exclude=exclude,
    )


def write_concept_edit(
    path: str,
    concept_id: str,
    body: str,
    expected_source_digest: str,
    *,
    exclude: Sequence[str] = (),
) -> dict[str, JsonValue]:
    """Commit one body replacement after staging, validation and freshness checks."""
    return _edit_concept(
        path,
        concept_id,
        body,
        expected_source_digest,
        write=True,
        exclude=exclude,
    )
