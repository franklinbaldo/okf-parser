"""Frontmatter edits written as SQL (RFC 0005), run by the native binary.

Each concept type is a table named for its ``type``. Scalar fields are
``VARCHAR`` columns and flat scalar lists are list columns. The script runs in
a sandboxed in-memory DuckDB, and the final tables are the answer: a changed
value sets the field, ``NULL`` removes it, and a dropped (or renamed) column
removes it where it was authored. Rows and the ``__okf_*`` columns cannot
change; mappings, nested lists, and scalar/list mixtures are not writable.
Declared scalar fields stay typed/read-only, while declared list fields are
typed and writable. See ``okf-db/src/apply.rs``.
"""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, Self

from pydantic import BaseModel, ConfigDict, Field, model_validator

from okf_parser.rust_core import native_result, normalize_exclude

if TYPE_CHECKING:
    from collections.abc import Sequence

    from pydantic import JsonValue


class ApplyError(ValueError):
    """Raised when an apply request is incomplete (neither SQL nor the full shorthand)."""


@dataclass(frozen=True, slots=True)
class _SqlEdit:
    sql: str


@dataclass(frozen=True, slots=True)
class _FieldUpdateEdit:
    type_name: str
    field_name: str
    from_value: str
    to_value: str


type _EditMode = _SqlEdit | _FieldUpdateEdit


@dataclass(frozen=True, slots=True)
class _DryRun:
    pass


@dataclass(frozen=True, slots=True)
class _Commit:
    expected_preview_token: str | None = None


type _WriteMode = _DryRun | _Commit


def _resolve_edit_mode(
    sql: str | None,
    type_name: str | None,
    field_name: str | None,
    from_value: str | None,
    to_value: str | None,
) -> _EditMode:
    shorthand = (type_name, field_name, from_value, to_value)
    has_any_shorthand = any(value is not None for value in shorthand)
    if sql is not None:
        if has_any_shorthand:
            msg = "sql and type_name/field_name/from_value/to_value are mutually exclusive"
            raise ApplyError(msg)
        if not sql.strip():
            msg = "sql must not be blank"
            raise ApplyError(msg)
        return _SqlEdit(sql=sql)
    if (
        type_name is not None
        and field_name is not None
        and from_value is not None
        and to_value is not None
    ):
        if not type_name.strip():
            msg = "type_name must not be blank"
            raise ApplyError(msg)
        if not field_name.strip():
            msg = "field_name must not be blank"
            raise ApplyError(msg)
        return _FieldUpdateEdit(
            type_name=type_name,
            field_name=field_name,
            from_value=from_value,
            to_value=to_value,
        )
    msg = "either --sql, or --type/--field/--from/--to together, are required"
    raise ApplyError(msg)


def _resolve_write_mode(
    *,
    write: bool,
    expected_preview_token: str | None,
) -> _WriteMode:
    if write:
        return _Commit(expected_preview_token=expected_preview_token)
    if expected_preview_token is not None:
        msg = "expected_preview_token requires write=true"
        raise ApplyError(msg)
    return _DryRun()


class _ApplyRequest(BaseModel):
    """The ``__apply`` request the binary validates."""

    model_config = ConfigDict(frozen=True, serialize_by_alias=True)

    path: str
    sql: str | None
    type_name: str | None = Field(serialization_alias="type")
    field: str | None
    from_value: str | None = Field(serialization_alias="from")
    to: str | None
    exclude: list[str]
    spec_template: str | None
    write: bool
    expected_preview_token: str | None


class _ValidationItem(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    code: str
    path: str
    message: str


class _ApplyReport(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    changed_paths: tuple[str, ...]
    skipped_paths: tuple[str, ...]
    succeeded: bool
    written: bool
    validation: tuple[_ValidationItem, ...]
    conflict_paths: tuple[str, ...]
    error: str | None = None
    preview_token: str | None = None

    @model_validator(mode="after")
    def _validate_invariants(self) -> Self:
        if self.written and (
            not self.succeeded
            or self.error is not None
            or self.skipped_paths
            or self.validation
            or self.conflict_paths
        ):
            msg = "ApplyReport cannot be written unless succeeded without error/skips/conflicts"
            raise ValueError(msg)
        if self.succeeded and self.error is not None:
            msg = "ApplyReport cannot report an error when succeeded is true"
            raise ValueError(msg)
        if not self.succeeded and self.error is None:
            msg = "ApplyReport must report an error when succeeded is false"
            raise ValueError(msg)
        return self


def apply_bundle(  # each argument is an independent public CLI flag.
    path: str,
    *,
    sql: str | None = None,
    type_name: str | None = None,
    field_name: str | None = None,
    from_value: str | None = None,
    to_value: str | None = None,
    write: bool = False,
    exclude: Sequence[str] = (),
    spec_template: str | None = None,
    expected_preview_token: str | None = None,
) -> dict[str, JsonValue]:
    """Preview, or with ``write`` commit, a frontmatter edit written as SQL.

    ``sql`` is the script; ``type_name``/``field_name``/``from_value``/
    ``to_value`` together are the shorthand for one ``UPDATE``. A script that
    fails, or breaks the rules, answers with ``succeeded: false`` and
    ``error``; an incomplete or conflicting request raises :class:`ApplyError`.
    """
    edit_mode = _resolve_edit_mode(sql, type_name, field_name, from_value, to_value)
    write_mode = _resolve_write_mode(
        write=write,
        expected_preview_token=expected_preview_token,
    )
    normalized_exclude = list(normalize_exclude(exclude))
    match edit_mode:
        case _SqlEdit(sql=resolved_sql):
            req_sql = resolved_sql
            req_type = None
            req_field = None
            req_from = None
            req_to = None
        case _FieldUpdateEdit(
            type_name=req_type,
            field_name=req_field,
            from_value=req_from,
            to_value=req_to,
        ):
            req_sql = None
    match write_mode:
        case _DryRun():
            req_write = False
            token = None
        case _Commit(expected_preview_token=token):
            req_write = True
    result = native_result(
        "__apply",
        _ApplyRequest(
            path=str(Path(path).resolve()),
            sql=req_sql,
            type_name=req_type,
            field=req_field,
            from_value=req_from,
            to=req_to,
            exclude=normalized_exclude,
            spec_template=spec_template,
            write=req_write,
            expected_preview_token=token,
        ),
        {"request": ApplyError},
    )
    _ApplyReport.model_validate(result)
    return dict(result)
