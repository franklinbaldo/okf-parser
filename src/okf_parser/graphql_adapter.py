"""Optional read-only GraphQL projection over canonical OKF relations and TypeContract.

The binary renders the SDL and names every GraphQL type and field
(``okf-db/src/schema/graphql.rs``); this module only makes it executable,
resolving concepts from one bundle snapshot.
"""

from __future__ import annotations

import json
import math
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from datetime import date, datetime
from decimal import Decimal
from importlib import import_module
from pathlib import Path
from typing import TYPE_CHECKING
from uuid import UUID

from pydantic import BaseModel, ConfigDict

from okf_parser.bundle import Bundle, load_bundle
from okf_parser.schema_contract import (
    ContractNode,
    FieldContract,
    ListNode,
    RefNode,
    ScalarNode,
    SchemaExportError,
    contracts_from_json,
)
from okf_parser.schema_export import SCHEMA_ERRORS, SchemaRequest, native_schema

if TYPE_CHECKING:
    from types import ModuleType

    from graphql import GraphQLSchema

    from okf_parser.models import ConceptRecord

_GRAPHQL_INSTALL_MESSAGE = (
    "GraphQL execution requires the optional dependency; install okf-parser[graphql]"
)
_MAX_PAGE_SIZE = 1000
_PAGINATION_MESSAGE = "GraphQL pagination requires 0 <= offset and 1 <= first <= 1000"
_SMALL_INTEGERS = frozenset({"TINYINT", "SMALLINT", "INTEGER", "UTINYINT", "USMALLINT"})


class GraphQLAdapterUnavailableError(RuntimeError):
    """Raised when executable GraphQL support is requested without its extra."""


class GraphQLNameCollisionError(SchemaExportError):
    """Raised when distinct OKF structural paths map to one GraphQL name."""


@dataclass(frozen=True, slots=True)
class GraphQLResult:
    """JSON-ready result of one read-only GraphQL execution."""

    data: dict[str, object] | None
    errors: tuple[str, ...]


@dataclass(frozen=True, slots=True)
class _ProjectedField:
    original_name: str
    graphql_name: str
    contract: FieldContract


@dataclass(frozen=True, slots=True)
class _Projection:
    sdl: str
    type_names: dict[str, str]
    fields: dict[str, tuple[_ProjectedField, ...]]


class _GraphqlType(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    name: str
    fields: dict[str, str]


class _GraphqlAnswer(BaseModel):
    model_config = ConfigDict(frozen=True, extra="forbid")

    sdl: str
    types: dict[str, _GraphqlType]
    contracts: list[object]


def _graphql_module() -> ModuleType:
    try:
        return import_module("graphql")
    except ModuleNotFoundError as exc:
        raise GraphQLAdapterUnavailableError(_GRAPHQL_INSTALL_MESSAGE) from exc


def _effective_concept_type(concept: ConceptRecord) -> str:
    return concept.concept_type.strip()


def _native_projection(
    path: str,
    exclude: Sequence[str],
    *,
    infer_types: bool,
    casts: Sequence[str],
    spec_template: str | None,
) -> _Projection:
    result = native_schema(
        SchemaRequest(
            path=path,
            target="graphql",
            exclude=tuple(exclude),
            infer_types=infer_types,
            casts=tuple(casts),
            spec_template=spec_template,
        ),
        {**SCHEMA_ERRORS, "graphql_name_collision": GraphQLNameCollisionError},
    )
    answer = _GraphqlAnswer.model_validate(result)
    contracts = contracts_from_json({"contracts": answer.contracts})
    type_names: dict[str, str] = {}
    fields: dict[str, tuple[_ProjectedField, ...]] = {}
    for contract in contracts:
        graphql_type = answer.types[contract.concept_type]
        type_names[contract.concept_type] = graphql_type.name
        by_original = {field.name: field for field in contract.root.fields}
        fields[contract.concept_type] = tuple(
            _ProjectedField(original, graphql_name, by_original[original])
            for graphql_name, original in graphql_type.fields.items()
        )
    return _Projection(answer.sdl, type_names, fields)


def _scalar_graphql_type(node: ScalarNode) -> str:
    declared = node.declared_type
    if declared is not None:
        if declared.family == "integer":
            return "Int" if declared.sql.upper() in _SMALL_INTEGERS else "BigInt"
        declared_types = {
            "string": "String",
            "boolean": "Boolean",
            "float": "Float",
            "decimal": "Decimal",
            "date": "Date",
            "timestamp": "DateTime",
            "timestamptz": "DateTime",
            "uuid": "UUID",
        }
        return declared_types.get(declared.family, "JSON")
    observed_types = {
        "string": "String",
        "boolean": "Boolean",
        "integer": "BigInt",
        "number": "Float",
        "date": "Date",
        "datetime": "DateTime",
    }
    return observed_types[node.kind]


def export_graphql_sdl(
    path: str,
    exclude: Sequence[str] = (),
    *,
    infer_types: bool = False,
    casts: Sequence[str] = (),
    spec_template: str | None = None,
) -> str:
    """Export deterministic GraphQL SDL without requiring the GraphQL runtime extra."""
    return _native_projection(
        path,
        exclude,
        infer_types=infer_types,
        casts=casts,
        spec_template=spec_template,
    ).sdl


def _typed_values(
    bundle: Bundle,
    spec_template: str | None,
) -> dict[str, dict[str, dict[str, object]]]:
    if spec_template is None:
        return {}
    values: dict[str, dict[str, dict[str, object]]] = {}
    tables = bundle.sql(
        "SELECT table_name FROM information_schema.tables "
        "WHERE table_schema = 'okf_types' ORDER BY table_name",
        spec_template=spec_template,
    )
    for (concept_type,) in tables:
        quoted = '"' + str(concept_type).replace('"', '""') + '"'
        rows = bundle.sql(f"FROM okf_types.{quoted}", spec_template=spec_template).to_dicts()
        by_path: dict[str, dict[str, object]] = {}
        for row in rows:
            path = row.get("__okf_path")
            if isinstance(path, str):
                by_path[path] = row
        values[str(concept_type).lower()] = by_path
    return values


def _json_ready(value: object) -> object:
    if value is None or isinstance(value, (str, bool, int)):
        result = value
    elif isinstance(value, float):
        result = None if not math.isfinite(value) else value
    elif isinstance(value, Decimal):
        result = str(value)
    elif isinstance(value, (date, datetime)):
        result = value.isoformat()
    elif isinstance(value, UUID):
        result = str(value)
    elif isinstance(value, Mapping):
        result = {str(key): _json_ready(item) for key, item in value.items()}
    elif isinstance(value, (list, tuple)):
        result = [_json_ready(item) for item in value]
    else:
        result = str(value)
    return result


def _coerce_bool(value: object) -> bool:
    if isinstance(value, bool):
        return value
    if isinstance(value, str):
        lowered = value.strip().lower()
        if lowered == "true":
            return True
        if lowered == "false":
            return False
    msg = f"cannot coerce {value!r} to GraphQL Boolean"
    raise ValueError(msg)


def _coerce_int(value: object) -> int:
    if isinstance(value, bool):
        msg = f"cannot coerce boolean {value!r} to GraphQL Int"
        raise TypeError(msg)
    if isinstance(value, int):
        return value
    if isinstance(value, str):
        return int(value.strip())
    if isinstance(value, Decimal) and value == value.to_integral_value():
        return int(value)
    msg = f"cannot coerce {value!r} to GraphQL Int"
    raise ValueError(msg)


def _coerce_bigint(value: object) -> str:
    if isinstance(value, bool):
        msg = f"cannot coerce boolean {value!r} to GraphQL BigInt"
        raise TypeError(msg)
    if isinstance(value, int):
        return str(value)
    if isinstance(value, str):
        return str(int(value.strip()))
    msg = f"cannot coerce {value!r} to GraphQL BigInt"
    raise ValueError(msg)


def _coerce_float(value: object) -> float | None:
    if isinstance(value, bool):
        msg = f"cannot coerce boolean {value!r} to GraphQL Float"
        raise TypeError(msg)
    if isinstance(value, (int, float, Decimal)):
        number = float(value)
    elif isinstance(value, str):
        number = float(value.strip())
    else:
        msg = f"cannot coerce {value!r} to GraphQL Float"
        raise TypeError(msg)
    return None if not math.isfinite(number) else number


def _coerce_decimal(value: object) -> str:
    if isinstance(value, bool):
        msg = f"cannot coerce boolean {value!r} to GraphQL Decimal"
        raise TypeError(msg)
    return str(value)


def _coerce_date(value: object) -> object:
    if isinstance(value, datetime):
        return value.date().isoformat()
    if isinstance(value, date):
        return value.isoformat()
    if isinstance(value, str):
        return date.fromisoformat(value.strip()).isoformat()
    return _json_ready(value)


def _coerce_datetime(value: object) -> object:
    if isinstance(value, (date, datetime)):
        return value.isoformat()
    if isinstance(value, str):
        return value.strip()
    return _json_ready(value)


def _coerce_uuid(value: object) -> object:
    if isinstance(value, UUID):
        return str(value)
    if isinstance(value, str):
        return str(UUID(value.strip()))
    return _json_ready(value)


def _coerce_string(value: object) -> object:
    if isinstance(value, str):
        return value
    if isinstance(value, bool):
        return "true" if value else "false"
    return _json_ready(value)


_SCALAR_COERCERS = {
    "Boolean": _coerce_bool,
    "Int": _coerce_int,
    "BigInt": _coerce_bigint,
    "Float": _coerce_float,
    "Decimal": _coerce_decimal,
    "Date": _coerce_date,
    "DateTime": _coerce_datetime,
    "UUID": _coerce_uuid,
    "String": _coerce_string,
}


def _coerce_scalar(value: object, scalar: str) -> object:
    coercer = _SCALAR_COERCERS.get(scalar)
    return _json_ready(value) if coercer is None else coercer(value)


def _graphql_value(value: object, node: ContractNode) -> object:
    if value is None:
        return None
    while isinstance(node, RefNode):
        node = node.value
    if isinstance(node, ListNode):
        if not isinstance(value, (list, tuple)):
            return _json_ready(value)
        return [_graphql_value(item, node.item) for item in value]
    if isinstance(node, ScalarNode):
        return _coerce_scalar(value, _scalar_graphql_type(node))
    return _json_ready(value)


def _lookup_typed_field(
    typed: Mapping[str, object],
    frontmatter: Mapping[str, object],
    name: str,
) -> object:
    if name in typed:
        return typed[name]
    lowered = name.lower()
    for key, item in typed.items():
        if key.lower() == lowered:
            return item
    return frontmatter.get(name)


class _Runtime:
    def __init__(
        self,
        bundle: Bundle,
        projection: _Projection,
        typed_values: dict[str, dict[str, dict[str, object]]],
    ) -> None:
        missing = sorted(
            {
                _effective_concept_type(concept)
                for concept in bundle.concepts
                if _effective_concept_type(concept) not in projection.type_names
            }
        )
        if missing:
            missing_list = ", ".join(repr(item) for item in missing)
            msg = f"bundle contains concept types absent from GraphQL projection: {missing_list}"
            raise SchemaExportError(msg)
        self.bundle = bundle
        self.projection = projection
        self.typed_values = {key.lower(): value for key, value in typed_values.items()}
        self.links_by_source: dict[str, list[dict[str, object]]] = {}
        self.links_by_target: dict[str, list[dict[str, object]]] = {}
        for link in bundle.links:
            entry: dict[str, object] = {
                "sourceId": link.source_id,
                "rawTarget": link.raw_target,
                "targetId": link.target_id,
                "exists": link.exists,
                "origin": link.origin,
            }
            self.links_by_source.setdefault(link.source_id, []).append(entry)
            if link.target_id is not None:
                self.links_by_target.setdefault(link.target_id, []).append(entry)
        self.diagnostics_by_path: dict[str, list[dict[str, object]]] = {}
        for diagnostic in bundle.validate():
            self.diagnostics_by_path.setdefault(diagnostic.path, []).append(
                {
                    "code": diagnostic.code,
                    "severity": diagnostic.severity.value,
                    "path": diagnostic.path,
                    "message": diagnostic.message,
                }
            )

    def _record(self, concept: ConceptRecord) -> dict[str, object]:
        concept_id = concept.concept_id
        concept_type = _effective_concept_type(concept)
        path = concept.path
        frontmatter_object = json.loads(concept.frontmatter_json)
        frontmatter = dict(frontmatter_object) if isinstance(frontmatter_object, dict) else {}
        typed = self.typed_values.get(concept_type.lower(), {}).get(path, {})
        record: dict[str, object] = {
            "__typename": self.projection.type_names[concept_type],
            "id": concept_id,
            "logicalKey": concept.logical_key,
            "path": path,
            "type": concept_type,
            "title": concept.title,
            "description": concept.description,
            "sourceDigest": concept.source_digest,
            "parsedDigest": concept.parsed_digest,
            "body": concept.body,
            "frontmatter": _json_ready(frontmatter),
            "links": self.links_by_source.get(concept_id, []),
            "reverseLinks": self.links_by_target.get(concept_id, []),
            "diagnostics": self.diagnostics_by_path.get(path, []),
        }
        for projected in self.projection.fields.get(concept_type, ()):
            value = _lookup_typed_field(typed, frontmatter, projected.original_name)
            record[projected.graphql_name] = _graphql_value(value, projected.contract.value)
        return record

    @staticmethod
    def _pagination(arguments: Mapping[str, object]) -> tuple[int, int]:
        first_raw = arguments.get("first")
        offset_raw = arguments.get("offset")
        if first_raw is None:
            first = 50
        elif isinstance(first_raw, bool) or not isinstance(first_raw, int):
            raise ValueError(_PAGINATION_MESSAGE)
        else:
            first = first_raw
        if offset_raw is None:
            offset = 0
        elif isinstance(offset_raw, bool) or not isinstance(offset_raw, int):
            raise ValueError(_PAGINATION_MESSAGE)
        else:
            offset = offset_raw
        if first < 1 or first > _MAX_PAGE_SIZE or offset < 0:
            raise ValueError(_PAGINATION_MESSAGE)
        return first, offset

    def resolve_concept(
        self,
        _root: object,
        _info: object,
        **arguments: object,
    ) -> dict[str, object] | None:
        """Resolve one canonical concept by exact ID."""
        concept_id = arguments.get("id")
        if not isinstance(concept_id, str):
            return None
        matches = [concept for concept in self.bundle.concepts if concept.concept_id == concept_id]
        return self._record(matches[0]) if matches else None

    def resolve_concepts(
        self,
        _root: object,
        _info: object,
        **arguments: object,
    ) -> list[dict[str, object]]:
        """Resolve canonical concepts with deterministic bounded pagination."""
        first, offset = self._pagination(arguments)
        concept_type = arguments.get("type")
        selected = sorted(
            (
                concept
                for concept in self.bundle.concepts
                if not isinstance(concept_type, str)
                or _effective_concept_type(concept) == concept_type
            ),
            key=lambda concept: concept.concept_id,
        )
        return [self._record(concept) for concept in selected[offset : offset + first]]


def _build_executable_schema(sdl: str, runtime: _Runtime) -> GraphQLSchema:
    module = _graphql_module()
    schema = module.build_schema(sdl)
    query_type = schema.get_type("Query")
    concept_type = schema.get_type("Concept")
    if query_type is None or concept_type is None:
        message = "generated GraphQL schema is missing Query or Concept"
        raise RuntimeError(message)
    query_type.fields["concept"].resolve = runtime.resolve_concept
    query_type.fields["concepts"].resolve = runtime.resolve_concepts

    def resolve_type(value: Mapping[str, object], _info: object, _abstract: object) -> object:
        return value.get("__typename")

    concept_type.resolve_type = resolve_type
    return schema


class GraphQLReadAdapter:
    """Embedded executable read-only GraphQL schema over one OKF bundle snapshot."""

    def __init__(
        self,
        path: str,
        exclude: Sequence[str] = (),
        *,
        infer_types: bool = False,
        casts: Sequence[str] = (),
        spec_template: str | None = None,
    ) -> None:
        """Build a host-embeddable read-only schema for one OKF bundle snapshot."""
        bundle = load_bundle(Path(path), exclude)
        projection = _native_projection(
            path,
            exclude,
            infer_types=infer_types,
            casts=casts,
            spec_template=spec_template,
        )
        runtime = _Runtime(bundle, projection, _typed_values(bundle, spec_template))
        self._schema = _build_executable_schema(projection.sdl, runtime)

    @property
    def schema(self) -> GraphQLSchema:
        """Return the embedded GraphQLSchema for host-owned transport integration."""
        return self._schema

    def execute(
        self,
        query: str,
        variables: Mapping[str, object] | None = None,
    ) -> GraphQLResult:
        """Execute one read-only query and return JSON-ready data and errors."""
        module = _graphql_module()
        result = module.graphql_sync(
            self._schema,
            query,
            variable_values=dict(variables) if variables is not None else None,
        )
        data = result.data if isinstance(result.data, dict) else None
        errors = tuple(str(error) for error in (result.errors or ()))
        return GraphQLResult(data=data, errors=errors)


def build_graphql_schema(
    path: str,
    exclude: Sequence[str] = (),
    *,
    infer_types: bool = False,
    casts: Sequence[str] = (),
    spec_template: str | None = None,
) -> GraphQLSchema:
    """Build an executable read-only GraphQLSchema without starting an HTTP server."""
    return GraphQLReadAdapter(
        path,
        exclude,
        infer_types=infer_types,
        casts=casts,
        spec_template=spec_template,
    ).schema


__all__ = [
    "GraphQLAdapterUnavailableError",
    "GraphQLNameCollisionError",
    "GraphQLReadAdapter",
    "GraphQLResult",
    "build_graphql_schema",
    "export_graphql_sdl",
]
