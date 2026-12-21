"""Lossless logical-type IR for types read back from DuckDB's catalog.

DuckDB remains the parser and normalizer. This module only classifies the
normalized ``data_type`` returned by ``duckdb_columns()`` so exporters do not
collapse physical intent into the smaller observation ``CastKind`` vocabulary.
"""

from __future__ import annotations

import re
from dataclasses import dataclass
from typing import TYPE_CHECKING, Literal

from pydantic import BaseModel, ConfigDict

if TYPE_CHECKING:
    from okf_parser.schema_contract import CastKind

type DuckDBTypeFamily = Literal[
    "string",
    "boolean",
    "integer",
    "float",
    "decimal",
    "date",
    "timestamp",
    "timestamptz",
    "uuid",
    "list",
    "unsupported",
]

_INTEGER_TYPES = frozenset(
    {
        "TINYINT",
        "SMALLINT",
        "INTEGER",
        "BIGINT",
        "HUGEINT",
        "UTINYINT",
        "USMALLINT",
        "UINTEGER",
        "UBIGINT",
        "UHUGEINT",
    }
)
_JS_SAFE_INTEGER_TYPES = frozenset(
    {"TINYINT", "SMALLINT", "INTEGER", "UTINYINT", "USMALLINT", "UINTEGER"}
)
_SCALAR_FAMILIES: dict[str, DuckDBTypeFamily] = {
    "VARCHAR": "string",
    "BOOLEAN": "boolean",
    **dict.fromkeys(_INTEGER_TYPES, "integer"),
    "FLOAT": "float",
    "REAL": "float",
    "DOUBLE": "float",
    "DATE": "date",
    "TIMESTAMP": "timestamp",
    "TIMESTAMP_S": "timestamp",
    "TIMESTAMP_MS": "timestamp",
    "TIMESTAMP_NS": "timestamp",
    "TIMESTAMPTZ": "timestamptz",
    "TIMESTAMP WITH TIME ZONE": "timestamptz",
    "UUID": "uuid",
}
_DECIMAL_RE = re.compile(
    r"^(?:DECIMAL|NUMERIC)\s*\(\s*(?P<precision>\d+)(?:\s*,\s*(?P<scale>\d+))?\s*\)$"
)


@dataclass(frozen=True, slots=True)
class DuckDBLogicalType:
    """One DuckDB catalog type without throwing away physical detail."""

    sql: str
    family: DuckDBTypeFamily
    precision: int | None = None
    scale: int | None = None
    element: DuckDBLogicalType | None = None

    def __post_init__(self) -> None:
        """Enforce structural invariants across family, precision/scale, and element."""
        if self.family == "list":
            if self.element is None:
                msg = "list DuckDBLogicalType requires an element type"
                raise ValueError(msg)
        elif self.element is not None:
            msg = f"non-list DuckDBLogicalType ({self.family}) must not carry an element type"
            raise ValueError(msg)
        if self.family == "decimal":
            if (self.precision is None) != (self.scale is None):
                msg = "decimal DuckDBLogicalType must specify both precision and scale or neither"
                raise ValueError(msg)
            if (
                self.precision is not None
                and self.scale is not None
                and (self.precision < 0 or self.scale < 0)
            ):
                msg = "decimal DuckDBLogicalType precision and scale must be non-negative"
                raise ValueError(msg)
        elif self.precision is not None or self.scale is not None:
            msg = f"non-decimal DuckDBLogicalType ({self.family}) must not carry precision or scale"
            raise ValueError(msg)

    @property
    def cast_kind(self) -> CastKind | None:
        """Return the legacy scalar vocabulary where it remains adequate."""
        kinds: dict[DuckDBTypeFamily, CastKind] = {
            "string": "string",
            "boolean": "boolean",
            "integer": "integer",
            "float": "number",
            "decimal": "number",
            "date": "date",
            "timestamp": "datetime",
            "timestamptz": "datetime",
            "uuid": "string",
        }
        return kinds.get(self.family)

    @property
    def is_js_safe_integer(self) -> bool:
        """Whether every value of this integral type fits ECMAScript's safe range."""
        return self.family == "integer" and self.sql.upper() in _JS_SAFE_INTEGER_TYPES


def _decimal_parameters(sql: str) -> tuple[int | None, int | None]:
    match = _DECIMAL_RE.fullmatch(sql.upper())
    if match is None:
        return None, None
    scale = match.group("scale")
    return int(match.group("precision")), int(scale) if scale is not None else 0


def _is_decimal_spelling(key: str) -> bool:
    return key in {"DECIMAL", "NUMERIC"} or _DECIMAL_RE.fullmatch(key) is not None


def logical_type_from_catalog(
    data_type: str,
    *,
    numeric_precision: int | None = None,
    numeric_scale: int | None = None,
    element: DuckDBLogicalType | None = None,
) -> DuckDBLogicalType:
    """Classify a normalized catalog type while always preserving its SQL identity."""
    sql = " ".join(data_type.strip().split())
    key = sql.upper()
    if key.endswith("[]"):
        resolved_element = element if element is not None else logical_type_from_catalog(sql[:-2])
        return DuckDBLogicalType(sql=sql, family="list", element=resolved_element)
    if _is_decimal_spelling(key):
        if numeric_precision is not None and numeric_scale is not None:
            precision, scale = numeric_precision, numeric_scale
        else:
            precision, scale = _decimal_parameters(sql)
        return DuckDBLogicalType(sql, "decimal", precision=precision, scale=scale)
    return DuckDBLogicalType(sql, _SCALAR_FAMILIES.get(key, "unsupported"))


class WireLogicalType(BaseModel):
    """Strict wire representation of a DuckDB logical type from the native binary."""

    model_config = ConfigDict(frozen=True, extra="forbid")

    sql: str
    family: DuckDBTypeFamily
    precision: int | None = None
    scale: int | None = None
    element: WireLogicalType | None = None

    def to_logical_type(self) -> DuckDBLogicalType:
        """Convert to ``DuckDBLogicalType`` and verify family matches the classifier."""
        element = None if self.element is None else self.element.to_logical_type()
        resolved = logical_type_from_catalog(
            self.sql,
            numeric_precision=self.precision,
            numeric_scale=self.scale,
            element=element,
        )
        if resolved.family != self.family:
            msg = (
                f"wire logical type {self.sql!r} claims family {self.family!r}, "
                f"but catalog classifies it as {resolved.family!r}"
            )
            raise ValueError(msg)
        return resolved


WireLogicalType.model_rebuild()
