"""Query a loaded bundle with SQL: ``Bundle.sql()`` (RFC 0024 phase 4).

The binary materializes the bundle the caller holds into a fresh in-memory
DuckDB (``concepts``, ``links``, ``reserved``, ``diagnostics`` and, with a
spec template, one table per declared type), locks external access, and runs
one read-only query. Values cross as JSON, text where a JSON number would
lose precision or meaning, and are read back here by each column's DuckDB
type: ``DECIMAL`` as :class:`~decimal.Decimal`, temporal types as
:mod:`datetime` values, ``BLOB`` as bytes, ``JSON`` parsed, lists, structs
and maps recursively.
"""

from __future__ import annotations

import json
import uuid
from dataclasses import dataclass
from datetime import UTC, date, datetime, time
from decimal import Decimal
from typing import TYPE_CHECKING

from pydantic import BaseModel, ConfigDict, JsonValue

from okf_parser.declared_schema import DeclaredSchemaError
from okf_parser.rust_core import native_result
from okf_parser.type_specs import SpecTemplateError

if TYPE_CHECKING:
    from collections.abc import Callable, Iterator, Mapping
    from pathlib import Path

    from okf_parser.bundle import Bundle


class SqlError(ValueError):
    """The query is not valid SQL, or not one read-only query."""


@dataclass(frozen=True, slots=True)
class SqlColumn:
    """One result column: its name and DuckDB type, as ``DESCRIBE`` spells it."""

    name: str
    type: str


@dataclass(frozen=True, slots=True)
class SqlResult:
    """The rows of one query, in the order the query produced them."""

    columns: tuple[SqlColumn, ...]
    rows: tuple[tuple[object, ...], ...]
    truncated: bool = False
    """Whether ``limit`` cut the rows short."""

    def __post_init__(self) -> None:
        """Ensure every row matches the declared column width."""
        width = len(self.columns)
        for index, row in enumerate(self.rows):
            if len(row) != width:
                msg = f"SqlResult row {index} has {len(row)} values, expected {width}"
                raise ValueError(msg)

    @property
    def column_names(self) -> tuple[str, ...]:
        """The result's column names, in order."""
        return tuple(column.name for column in self.columns)

    def to_dicts(self) -> list[dict[str, object]]:
        """Every row as a mapping of column name to value."""
        names = self.column_names
        return [dict(zip(names, row, strict=True)) for row in self.rows]

    def __iter__(self) -> Iterator[tuple[object, ...]]:
        """Iterate the rows."""
        return iter(self.rows)

    def __len__(self) -> int:
        """The number of rows."""
        return len(self.rows)


_MATCHING_CLOSERS: dict[str, str] = {"(": ")", "[": "]"}


@dataclass(frozen=True, slots=True)
class _SqlScalar:
    sql: str
    upper: str


@dataclass(frozen=True, slots=True)
class _SqlList:
    element: _SqlType


@dataclass(frozen=True, slots=True)
class _SqlStruct:
    fields: tuple[tuple[str, _SqlType], ...]


@dataclass(frozen=True, slots=True)
class _SqlMap:
    key: _SqlType
    value: _SqlType


@dataclass(frozen=True, slots=True)
class _SqlUnion:
    members: tuple[tuple[str, _SqlType], ...]


type _SqlType = _SqlScalar | _SqlList | _SqlStruct | _SqlMap | _SqlUnion


def _scan_quoted(text: str, start: int, quote: str) -> int:
    """Return the index right after a SQL quoted span, handling doubled quotes."""
    index = start + 1
    length = len(text)
    while index < length:
        if text[index] == quote:
            if index + 1 < length and text[index + 1] == quote:
                index += 2
                continue
            return index + 1
        index += 1
    msg = f"unclosed quote {quote!r} in SQL type fragment: {text!r}"
    raise ValueError(msg)


def _split_top_level(text: str) -> list[str]:
    """Split ``text`` at commas outside parentheses, brackets and quotes."""
    parts: list[str] = []
    stack: list[str] = []
    start = 0
    index = 0
    length = len(text)
    while index < length:
        character = text[index]
        if character in ('"', "'"):
            index = _scan_quoted(text, index, character)
            continue
        if character in _MATCHING_CLOSERS:
            stack.append(_MATCHING_CLOSERS[character])
        elif character in (")", "]"):
            if not stack or stack[-1] != character:
                msg = f"unbalanced delimiter {character!r} in SQL type fragment: {text!r}"
                raise ValueError(msg)
            stack.pop()
        elif character == "," and not stack:
            parts.append(text[start:index].strip())
            start = index + 1
        index += 1
    if stack:
        msg = f"unclosed delimiter(s) in SQL type fragment: {text!r}"
        raise ValueError(msg)
    parts.append(text[start:].strip())
    return [part for part in parts if part]


def _struct_field(spec: str) -> tuple[str, str]:
    """``name TYPE`` or ``"quoted name" TYPE`` of one struct or union field."""
    spec = spec.strip()
    if spec.startswith('"'):
        end = _scan_quoted(spec, 0, '"')
        return spec[1 : end - 1].replace('""', '"'), spec[end:].strip()
    name, _, field_type = spec.partition(" ")
    return name, field_type.strip()


def _top_level_delimiters(text: str) -> list[tuple[str, int, int]]:
    """Return balanced top-level ``(open_char, open_idx, close_idx)`` spans."""
    spans: list[tuple[str, int, int]] = []
    stack: list[tuple[str, str, int]] = []
    index = 0
    length = len(text)
    while index < length:
        character = text[index]
        if character in ('"', "'"):
            index = _scan_quoted(text, index, character)
            continue
        closer = _MATCHING_CLOSERS.get(character)
        if closer is not None:
            stack.append((character, closer, index))
        elif character in (")", "]"):
            if not stack or stack[-1][1] != character:
                msg = f"unbalanced delimiter {character!r} in SQL type fragment: {text!r}"
                raise ValueError(msg)
            opener, _, open_idx = stack.pop()
            if not stack:
                spans.append((opener, open_idx, index))
        index += 1
    if stack:
        msg = f"unclosed delimiter(s) in SQL type fragment: {text!r}"
        raise ValueError(msg)
    return spans


def _parse_sql_type(raw: str) -> _SqlType:
    """Parse a DuckDB type string without collapsing whitespace inside quotes."""
    text = raw.strip()
    spans = _top_level_delimiters(text)
    if spans:
        opener, open_idx, close_idx = spans[-1]
        if close_idx == len(text) - 1:
            if opener == "[":
                return _SqlList(element=_parse_sql_type(text[:open_idx]))
            head = " ".join(text[:open_idx].split()).upper()
            inner = text[open_idx + 1 : close_idx]
            if head == "STRUCT":
                specs = (_struct_field(spec) for spec in _split_top_level(inner))
                fields = tuple((name, _parse_sql_type(field_type)) for name, field_type in specs)
                return _SqlStruct(fields=fields)
            if head == "UNION":
                specs = (_struct_field(spec) for spec in _split_top_level(inner))
                members = tuple((name, _parse_sql_type(member_type)) for name, member_type in specs)
                return _SqlUnion(members=members)
            if head == "MAP":
                parts = _split_top_level(inner)
                if len(parts) != 2:  # noqa: PLR2004 - MAP takes key and value types.
                    msg = f"MAP type requires exactly 2 arguments: {text!r}"
                    raise ValueError(msg)
                return _SqlMap(key=_parse_sql_type(parts[0]), value=_parse_sql_type(parts[1]))
    normalized = " ".join(text.split())
    return _SqlScalar(sql=normalized, upper=normalized.upper())


_TEXT_DECODERS: dict[str, Callable[[str], object]] = {
    "HUGEINT": int,
    "UHUGEINT": int,
    "FLOAT": float,
    "REAL": float,
    "DOUBLE": float,
    "UUID": uuid.UUID,
    "BLOB": bytes.fromhex,
    "JSON": json.loads,
    "DATE": date.fromisoformat,
    "TIME": time.fromisoformat,
    "TIMETZ": time.fromisoformat,
    "TIME WITH TIME ZONE": time.fromisoformat,
}
"""Types whose JSON form is text, by exact name."""


def _decode_text(value: str, upper: str) -> object:
    decoder = _TEXT_DECODERS.get(upper)
    if decoder is not None:
        return (
            _temporal(decoder, value)
            if upper in {"DATE", "TIME", "TIMETZ", "TIME WITH TIME ZONE"}
            else decoder(value)
        )
    if upper.startswith("DECIMAL"):
        return Decimal(value)
    if upper.startswith("TIMESTAMP"):
        moment = _temporal(datetime.fromisoformat, value)
        if isinstance(moment, datetime) and (upper == "TIMESTAMPTZ" or "TIME ZONE" in upper):
            return moment.astimezone(UTC)
        return moment
    return value


def _temporal[T](parse: Callable[[str], T], value: str) -> T | str:
    """``infinity`` and ``-infinity`` have no :mod:`datetime` form; keep them."""
    try:
        return parse(value)
    except ValueError:
        return value


def _decode_ast(value: JsonValue, sql_type: _SqlType) -> object:
    decoded: object = value
    if value is not None:
        match sql_type:
            case _SqlList(element=element) if isinstance(value, list):
                decoded = [_decode_ast(item, element) for item in value]
            case _SqlStruct(fields=fields) if isinstance(value, dict):
                field_map = dict(fields)
                decoded = {
                    name: (_decode_ast(item, field_map[name]) if name in field_map else item)
                    for name, item in value.items()
                }
            case _SqlMap(key=key_type, value=value_type) if isinstance(value, list):
                pairs = [
                    (_decode_ast(pair[0], key_type), _decode_ast(pair[1], value_type))
                    for pair in value
                    if isinstance(pair, list) and len(pair) == 2  # noqa: PLR2004 - key and value.
                ]
                try:
                    decoded = dict(pairs)
                except TypeError:
                    decoded = pairs
            case _SqlUnion(members=members) if isinstance(value, dict) and len(value) == 1:
                member_map = dict(members)
                tag, payload = next(iter(value.items()))
                if tag in member_map:
                    decoded = {tag: _decode_ast(payload, member_map[tag])}
            case _SqlScalar(upper=upper) if isinstance(value, str):
                decoded = _decode_text(value, upper)
            case _:
                pass
    return decoded


def decode_value(value: JsonValue, sql_type: str) -> object:
    """Read one JSON-encoded DuckDB value back as the Python value its type means."""
    if value is None:
        return None
    return _decode_ast(value, _parse_sql_type(sql_type))


class _SqlRequest(BaseModel):
    """The ``__sql`` request the binary validates."""

    model_config = ConfigDict(frozen=True)

    bundle: dict[str, JsonValue]
    query: str
    spec_template: str | None
    limit: int | None


class _Column(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    name: str
    type: str


class _Result(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    columns: tuple[_Column, ...]
    rows: tuple[tuple[JsonValue, ...], ...]
    truncated: bool


def bundle_records(bundle: Bundle) -> Mapping[str, JsonValue]:
    """The records a `Bundle` holds, as the binary's requests carry them."""
    return {
        "root": str(bundle.root),
        "concepts": [record.model_dump(mode="json") for record in bundle.concepts],
        "reserved": [record.model_dump(mode="json") for record in bundle.reserved],
        "links": [record.model_dump(mode="json") for record in bundle.links],
        "diagnostics": [item.model_dump(mode="json") for item in bundle.diagnostics],
        "markdown_count": bundle.markdown_count,
    }


def query_bundle(
    bundle: Bundle,
    query: str,
    *,
    spec_template: str | None = None,
    limit: int | None = None,
    executable: Path | None = None,
) -> SqlResult:
    """Run one read-only query over ``bundle``; see :meth:`Bundle.sql`."""
    if limit is not None and (isinstance(limit, bool) or limit < 0):
        msg = "limit must be a non-negative integer"
        raise ValueError(msg)
    result = native_result(
        "__sql",
        _SqlRequest(
            bundle=dict(bundle_records(bundle)),
            query=query,
            spec_template=spec_template,
            limit=limit,
        ),
        {
            "query": SqlError,
            "spec_template": SpecTemplateError,
            "declared_schema": DeclaredSchemaError,
        },
        executable=executable,
    )
    answer = _Result.model_validate(result)
    columns = tuple(SqlColumn(column.name, column.type) for column in answer.columns)
    parsed_types = tuple(_parse_sql_type(column.type) for column in columns)
    rows = tuple(
        tuple(
            _decode_ast(value, sql_type) for value, sql_type in zip(row, parsed_types, strict=True)
        )
        for row in answer.rows
    )
    return SqlResult(columns=columns, rows=rows, truncated=answer.truncated)
