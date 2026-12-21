"""Project shared OKF schema contracts into Pydantic runtime models and source."""

from __future__ import annotations

import hashlib
import json
import keyword
import unicodedata
from dataclasses import dataclass, field
from datetime import date, datetime
from decimal import Decimal
from types import MappingProxyType
from typing import TYPE_CHECKING, Any, ForwardRef, Literal, cast
from uuid import UUID

from pydantic import BaseModel, ConfigDict, Field, create_model

from okf_parser.schema_contract import (
    AnyNode,
    ContractNode,
    ListNode,
    LiteralNode,
    ObjectNode,
    RefNode,
    ScalarNode,
    SchemaNameCollisionError,
    SchemaReferenceError,
    TypeContract,
    model_name,
)

if TYPE_CHECKING:
    from collections.abc import Mapping

    from okf_parser.schema_contract import CastKind

type FieldDefinition = tuple[Any, Any]
type StructuralPath = tuple[str, ...]

_PROTECTED_PYDANTIC_NAMES = frozenset(dir(BaseModel)) | {"model_config"}
_MAX_PYDANTIC_FIELD_NAME = 32
_MAX_PYDANTIC_MODEL_NAME = 40
_MAX_COMPACT_ANNOTATION = 50
_MAX_STRING_LITERAL = 64
_MAX_SOURCE_LINE = 100


@dataclass(frozen=True, slots=True)
class PydanticFieldName:
    """One safe Python attribute and its authored alias, when one is required."""

    python_name: str
    alias: str | None


@dataclass(slots=True)
class PydanticModelNameRegistry:
    """Reject module-global model-name collisions with structural provenance."""

    owners: dict[str, StructuralPath] = field(default_factory=dict)

    def register(self, name: str, path: StructuralPath) -> None:
        """Claim one emitted model name for exactly one structural path."""
        previous = self.owners.get(name)
        if previous is not None and previous != path:
            message = (
                f"Pydantic model name {name!r} collides between structural paths "
                f"{_path_label(previous)} and {_path_label(path)}"
            )
            raise SchemaNameCollisionError(message)
        self.owners[name] = path


def _path_label(path: StructuralPath) -> str:
    return " -> ".join(repr(segment) for segment in path)


def _normalized_identifier(authored: str) -> str:
    normalized = unicodedata.normalize("NFKC", authored)
    candidate = "".join(
        character if character == "_" or character.isalnum() else "_" for character in normalized
    ).strip("_")
    if not candidate:
        candidate = "field"
    if candidate[0].isdigit():
        candidate = f"field_{candidate}"
    if not candidate.isidentifier():
        encoded = "".join(f"u{ord(character):04x}" for character in normalized)
        candidate = f"field_{encoded}" if encoded else "field"
    return candidate


def _bounded_identifier(candidate: str, source: str, *, limit: int, fallback: str) -> str:
    """Bound one generated identifier with a stable content digest."""
    if len(candidate) <= limit:
        return candidate
    digest = hashlib.sha256(source.encode("utf-8")).hexdigest()[:10]
    prefix = candidate[: limit - len(digest) - 1].rstrip("_") or fallback
    return f"{prefix}_{digest}"


def _pydantic_model_name(suggested: str, path: StructuralPath) -> str:
    """Keep emitted class names bounded while preserving CapWords spelling."""
    if len(suggested) <= _MAX_PYDANTIC_MODEL_NAME:
        return suggested
    provenance = "\x1f".join((*path, suggested))
    digest = hashlib.sha256(provenance.encode("utf-8")).hexdigest()[:10]
    suffix = f"H{digest}"
    prefix = suggested[: _MAX_PYDANTIC_MODEL_NAME - len(suffix)].rstrip("_") or "Model"
    return f"{prefix}{suffix}"


def pydantic_field_name(
    authored: str,
    used: dict[str, str],
) -> PydanticFieldName:
    """Map an authored YAML key to a bounded safe Pydantic attribute."""
    normalized = unicodedata.normalize("NFKC", authored)
    direct = (
        authored == normalized
        and authored.isidentifier()
        and not keyword.iskeyword(authored)
        and not authored.startswith("_")
        and not authored.startswith("model_")
        and authored not in _PROTECTED_PYDANTIC_NAMES
    )
    if direct:
        candidate = authored
        alias = None
    else:
        candidate = _normalized_identifier(authored)
        if candidate.startswith("model_"):
            candidate = f"field_{candidate}"
        elif (
            authored.startswith("_")
            or keyword.iskeyword(candidate)
            or candidate in _PROTECTED_PYDANTIC_NAMES
        ):
            candidate = f"{candidate.rstrip('_')}_"
        if candidate.startswith("_"):
            candidate = f"field{candidate}"
        alias = authored

    bounded = _bounded_identifier(
        candidate,
        authored,
        limit=_MAX_PYDANTIC_FIELD_NAME,
        fallback="field",
    )
    if bounded != candidate:
        candidate = bounded
        alias = authored

    previous = used.get(candidate)
    if previous is not None and previous != authored:
        message = (
            f"authored fields {previous!r} and {authored!r} both map to "
            f"Pydantic attribute {candidate!r}"
        )
        raise SchemaNameCollisionError(message)
    used[candidate] = authored
    return PydanticFieldName(candidate, alias)


def _python_type(kind: CastKind) -> type:
    return {
        "string": str,
        "boolean": bool,
        "integer": int,
        "number": float,
        "date": date,
        "datetime": datetime,
    }[kind]


@dataclass(frozen=True, slots=True)
class _DynamicContext:
    reference_names: Mapping[str, str]
    registry: PydanticModelNameRegistry = field(default_factory=PydanticModelNameRegistry)
    built_models: dict[str, type[BaseModel]] = field(default_factory=dict)
    needs_rebuild: set[str] = field(default_factory=set)


def _runtime_scalar(node: ScalarNode) -> object:
    declared = node.declared_type
    if declared is None:
        return _python_type(node.kind)
    return {
        "string": str,
        "boolean": bool,
        "integer": int,
        "float": float,
        "decimal": Decimal,
        "date": date,
        "timestamp": datetime,
        "timestamptz": datetime,
        "uuid": UUID,
        "unsupported": Any,
    }.get(declared.family, Any)


def _embedded_runtime_ref(
    node: ContractNode,
    *,
    enclosing_model: str,
    context: _DynamicContext,
) -> object | None:
    if isinstance(node, RefNode) and node.embedded:
        emitted = context.reference_names.get(node.concept_type)
        if emitted is None:
            msg = (
                f"embedded reference target {node.concept_type!r} is missing from schema contracts"
            )
            raise SchemaReferenceError(msg)
        built = context.built_models.get(emitted)
        if built is not None:
            return built
        context.needs_rebuild.add(enclosing_model)
        return ForwardRef(emitted)
    return None


def _runtime_annotation(
    node: ContractNode,
    *,
    suggested_name: str,
    path: StructuralPath,
    enclosing_model: str,
    context: _DynamicContext,
) -> object:
    embedded = _embedded_runtime_ref(node, enclosing_model=enclosing_model, context=context)
    if embedded is not None:
        return embedded
    carried = node
    while isinstance(carried, RefNode):
        # A reference is metadata about the value; the annotation is the value's.
        carried = carried.value
    result: object
    if isinstance(carried, ScalarNode):
        result = _runtime_scalar(carried)
    elif isinstance(carried, LiteralNode):
        result = cast("Any", Literal)[carried.value]
    elif isinstance(carried, AnyNode):
        result = Any
    elif isinstance(carried, ListNode):
        item: Any = _runtime_annotation(
            carried.item,
            suggested_name=f"{suggested_name}Item",
            path=(*path, "[]"),
            enclosing_model=enclosing_model,
            context=context,
        )
        if carried.item_nullable:
            item = item | None
        result = list[item]
    else:
        nested_model = _dynamic_model(suggested_name, carried, path=path, context=context)
        if nested_model.__name__ in context.needs_rebuild:
            context.needs_rebuild.add(enclosing_model)
        result = nested_model
    return result


def _dynamic_model(
    name: str,
    node: ObjectNode,
    *,
    path: StructuralPath,
    context: _DynamicContext,
) -> type[BaseModel]:
    emitted_name = _pydantic_model_name(name, path)
    context.registry.register(emitted_name, path)
    fields: dict[str, FieldDefinition] = {}
    used: dict[str, str] = {}
    for field_contract in node.fields:
        mapped = pydantic_field_name(field_contract.name, used)
        nested_name = model_name(f"{name}_{field_contract.name}", "Structure")
        annotation: Any = _runtime_annotation(
            field_contract.value,
            suggested_name=nested_name,
            path=(*path, field_contract.name),
            enclosing_model=emitted_name,
            context=context,
        )
        if field_contract.nullable:
            annotation = annotation | None
        default: Any = ... if field_contract.required else None
        references = (
            field_contract.value.reference_metadata
            if isinstance(field_contract.value, RefNode)
            else None
        )
        extra = {"x-okf-references": references} if references is not None else None
        if mapped.alias is not None or extra is not None:
            default = Field(default=default, alias=mapped.alias, json_schema_extra=extra)
        fields[mapped.python_name] = (annotation, default)
    model = create_model(
        emitted_name,
        __config__=ConfigDict(extra="allow"),
        **cast("dict[str, Any]", fields),
    )
    context.built_models[emitted_name] = model
    return model


def build_dynamic_pydantic_models(
    contracts: tuple[TypeContract, ...],
) -> dict[str, type[BaseModel]]:
    """Build dynamic Pydantic models under the same naming policy as source output."""
    context = _DynamicContext(
        reference_names=MappingProxyType(
            {
                contract.concept_type: _pydantic_model_name(
                    contract.model_name, (contract.concept_type,)
                )
                for contract in contracts
            }
        )
    )
    models: dict[str, type[BaseModel]] = {}
    for contract in contracts:
        models[contract.concept_type] = _dynamic_model(
            contract.model_name,
            contract.root,
            path=(contract.concept_type,),
            context=context,
        )
    if context.needs_rebuild:
        for emitted_name, model in context.built_models.items():
            if emitted_name in context.needs_rebuild:
                model.model_rebuild(_types_namespace=context.built_models)
    return models


@dataclass(slots=True)
class _SourceImports:
    datetime_names: set[str] = field(default_factory=set)
    typing_names: set[str] = field(default_factory=set)
    decimal: bool = False
    uuid: bool = False
    field: bool = False


@dataclass(frozen=True, slots=True)
class _SourceAnnotation:
    compact: str
    lines: tuple[str, ...] | None = None


@dataclass(frozen=True, slots=True)
class _RequiredFieldSpec:
    """Required field without alias or reference metadata: ``name: T``."""

    kind: Literal["required"] = "required"


@dataclass(frozen=True, slots=True)
class _NullableDefaultFieldSpec:
    """Optional nullable field without Field keywords: ``name: T | None = None``."""

    kind: Literal["nullable_default"] = "nullable_default"


@dataclass(frozen=True, slots=True)
class _ExplicitFieldSpec:
    """Field requiring ``Field(...)`` for ``default=None``, alias, or metadata."""

    default_none: bool
    alias: str | None = None
    references: dict[str, object] | None = None
    kind: Literal["explicit"] = "explicit"

    def __post_init__(self) -> None:
        if not self.default_none and self.alias is None and self.references is None:
            msg = "_ExplicitFieldSpec requires at least one Field(...) argument"
            raise ValueError(msg)


type _FieldRenderSpec = _RequiredFieldSpec | _NullableDefaultFieldSpec | _ExplicitFieldSpec


def _field_render_spec(
    *,
    required: bool,
    nullable: bool,
    alias: str | None,
    references: dict[str, object] | None,
) -> _FieldRenderSpec:
    if alias is not None or references is not None or (not required and not nullable):
        return _ExplicitFieldSpec(
            default_none=not required,
            alias=alias,
            references=references,
        )
    if required:
        return _RequiredFieldSpec()
    return _NullableDefaultFieldSpec()


@dataclass(frozen=True, slots=True)
class _SourceField:
    name: str
    annotation: _SourceAnnotation
    spec: _FieldRenderSpec


@dataclass(frozen=True, slots=True)
class _SourceModel:
    name: str
    fields: tuple[_SourceField, ...]


@dataclass(frozen=True, slots=True)
class _SourceContext:
    reference_names: Mapping[str, str]
    registry: PydanticModelNameRegistry = field(default_factory=PydanticModelNameRegistry)
    imports: _SourceImports = field(default_factory=_SourceImports)
    models: list[_SourceModel] = field(default_factory=list)
    needs_rebuild: set[str] = field(default_factory=set)


def _string_literal_parts(value: str) -> tuple[str, ...]:
    """Split a Python string literal so no emitted literal token is excessively long."""
    compact = json.dumps(value, ensure_ascii=False)
    if len(compact) <= _MAX_STRING_LITERAL:
        return (compact,)

    parts: list[str] = []
    current = ""
    for character in value:
        candidate = current + character
        if current and len(json.dumps(candidate, ensure_ascii=False)) > _MAX_STRING_LITERAL:
            parts.append(json.dumps(current, ensure_ascii=False))
            current = character
        else:
            current = candidate
    parts.append(json.dumps(current, ensure_ascii=False))
    return tuple(parts)


def _literal_source_annotation(value: str) -> _SourceAnnotation:
    compact_value = json.dumps(value, ensure_ascii=False)
    compact = f"Literal[{compact_value}]"
    if len(compact) <= _MAX_COMPACT_ANNOTATION:
        return _SourceAnnotation(compact)
    parts = list(_string_literal_parts(value))
    parts[-1] = f"{parts[-1]},"
    return _SourceAnnotation(
        compact,
        ("Literal[", *(f"    {part}" for part in parts), "]"),
    )


def _nullable_source_annotation(annotation: _SourceAnnotation) -> _SourceAnnotation:
    compact = f"{annotation.compact} | None"
    if annotation.lines is None and len(compact) <= _MAX_COMPACT_ANNOTATION:
        return _SourceAnnotation(compact)
    lines = list(annotation.lines or (annotation.compact,))
    lines[-1] = f"{lines[-1]} | None"
    return _SourceAnnotation(compact, tuple(lines))


def _list_source_annotation(item: _SourceAnnotation) -> _SourceAnnotation:
    compact = f"list[{item.compact}]"
    if item.lines is None and len(compact) <= _MAX_COMPACT_ANNOTATION:
        return _SourceAnnotation(compact)
    if item.lines is None:
        inner = [f"    {item.compact},"]
    else:
        inner = [f"    {line}" for line in item.lines]
        inner[-1] = f"{inner[-1]},"
    return _SourceAnnotation(compact, ("list[", *inner, "]"))


def _source_scalar(node: ScalarNode, imports: _SourceImports) -> _SourceAnnotation:
    declared = node.declared_type
    if declared is None:
        annotation = {
            "string": "str",
            "boolean": "bool",
            "integer": "int",
            "number": "float",
            "date": "date",
            "datetime": "datetime",
        }[node.kind]
    else:
        annotation = {
            "string": "str",
            "boolean": "bool",
            "integer": "int",
            "float": "float",
            "decimal": "Decimal",
            "date": "date",
            "timestamp": "datetime",
            "timestamptz": "datetime",
            "uuid": "UUID",
            "unsupported": "Any",
        }.get(declared.family, "Any")

    if annotation in {"date", "datetime"}:
        imports.datetime_names.add(annotation)
    elif annotation == "Decimal":
        imports.decimal = True
    elif annotation == "UUID":
        imports.uuid = True
    elif annotation == "Any":
        imports.typing_names.add("Any")
    return _SourceAnnotation(annotation)


def _source_annotation(
    node: ContractNode,
    *,
    suggested_name: str,
    path: StructuralPath,
    enclosing_model: str,
    context: _SourceContext,
) -> _SourceAnnotation:
    if isinstance(node, RefNode) and node.embedded:
        emitted = context.reference_names.get(node.concept_type)
        if emitted is None:
            msg = (
                f"embedded reference target {node.concept_type!r} is missing from schema contracts"
            )
            raise SchemaReferenceError(msg)
        context.needs_rebuild.add(enclosing_model)
        return _SourceAnnotation(emitted)
    carried = node
    while isinstance(carried, RefNode):
        # A reference is metadata about the value; the annotation is the value's.
        carried = carried.value
    if isinstance(carried, ScalarNode):
        return _source_scalar(carried, context.imports)
    if isinstance(carried, LiteralNode):
        context.imports.typing_names.add("Literal")
        return _literal_source_annotation(carried.value)
    if isinstance(carried, AnyNode):
        context.imports.typing_names.add("Any")
        return _SourceAnnotation("Any")
    if isinstance(carried, ListNode):
        item = _source_annotation(
            carried.item,
            suggested_name=f"{suggested_name}Item",
            path=(*path, "[]"),
            enclosing_model=enclosing_model,
            context=context,
        )
        if carried.item_nullable:
            item = _nullable_source_annotation(item)
        return _list_source_annotation(item)
    emitted_name = _collect_source_model(
        suggested_name,
        carried,
        path=path,
        context=context,
    )
    if emitted_name in context.needs_rebuild:
        context.needs_rebuild.add(enclosing_model)
    return _SourceAnnotation(emitted_name)


def _collect_source_model(
    name: str,
    node: ObjectNode,
    *,
    path: StructuralPath,
    context: _SourceContext,
) -> str:
    emitted_name = _pydantic_model_name(name, path)
    context.registry.register(emitted_name, path)
    used: dict[str, str] = {}
    source_fields: list[_SourceField] = []
    for field_contract in node.fields:
        mapped = pydantic_field_name(field_contract.name, used)
        nested_name = model_name(f"{name}_{field_contract.name}", "Structure")
        annotation = _source_annotation(
            field_contract.value,
            suggested_name=nested_name,
            path=(*path, field_contract.name),
            enclosing_model=emitted_name,
            context=context,
        )
        if field_contract.nullable:
            annotation = _nullable_source_annotation(annotation)
        value = field_contract.value
        references = value.reference_metadata if isinstance(value, RefNode) else None
        spec = _field_render_spec(
            required=field_contract.required,
            nullable=field_contract.nullable,
            alias=mapped.alias,
            references=references,
        )
        if isinstance(spec, _ExplicitFieldSpec):
            context.imports.field = True
        source_fields.append(_SourceField(mapped.python_name, annotation, spec))
    context.models.append(_SourceModel(emitted_name, tuple(source_fields)))
    return emitted_name


def _render_imports(
    imports: _SourceImports, *, has_models: bool, postponed: bool = False
) -> list[str]:
    standard: list[str] = []
    if imports.datetime_names:
        standard.append(f"from datetime import {', '.join(sorted(imports.datetime_names))}")
    if imports.decimal:
        standard.append("from decimal import Decimal")
    if imports.typing_names:
        standard.append(f"from typing import {', '.join(sorted(imports.typing_names))}")
    if imports.uuid:
        standard.append("from uuid import UUID")

    lines = ['"""Generated Pydantic models from OKF schema contracts."""']
    if postponed:
        # Only a forward reference needs postponed evaluation, and only an
        # embedded reference can produce one; every other module stays as it was.
        lines.extend(["", "from __future__ import annotations"])
    if standard:
        lines.extend(["", *standard])
    if has_models:
        pydantic_names = ["BaseModel", "ConfigDict"]
        if imports.field:
            pydantic_names.append("Field")
        if lines:
            lines.append("")
        lines.append(f"from pydantic import {', '.join(pydantic_names)}")
    return lines


def _render_annotation_assignment(field_contract: _SourceField, suffix: str) -> list[str]:
    annotation_lines = field_contract.annotation.lines or (field_contract.annotation.compact,)
    lines = [f"    {field_contract.name}: {annotation_lines[0]}"]
    lines.extend(f"    {line}" for line in annotation_lines[1:])
    lines[-1] = f"{lines[-1]}{suffix}"
    return lines


def _render_string_keyword(name: str, value: str) -> list[str]:
    compact = json.dumps(value, ensure_ascii=False)
    candidate = f"        {name}={compact},"
    if len(candidate) <= _MAX_SOURCE_LINE:
        return [candidate]
    parts = _string_literal_parts(value)
    return [
        f"        {name}=(",
        *(f"            {part}" for part in parts),
        "        ),",
    ]


def _extra_payload(references: dict[str, object]) -> str:
    return json.dumps({"x-okf-references": references}, ensure_ascii=False)


def _render_extra_keyword(references: dict[str, object]) -> list[str]:
    """Render `json_schema_extra`, breaking the payload when the line is too long."""
    compact = f"        json_schema_extra={_extra_payload(references)},"
    if len(compact) <= _MAX_SOURCE_LINE:
        return [compact]
    lines = ["        json_schema_extra={", '            "x-okf-references": {']
    lines.extend(
        f"                {json.dumps(key, ensure_ascii=False)}: "
        f"{json.dumps(value, ensure_ascii=False)},"
        for key, value in references.items()
    )
    lines.extend(["            },", "        },"])
    return lines


def _render_explicit_field(field_contract: _SourceField, spec: _ExplicitFieldSpec) -> list[str]:
    """Render a field requiring ``Field(...)`` for default, alias, or reference metadata."""
    annotation = field_contract.annotation
    references = spec.references
    keywords: list[str] = []
    if spec.default_none:
        keywords.append("default=None")
    if spec.alias is not None:
        keywords.append(f"alias={json.dumps(spec.alias, ensure_ascii=False)}")
    if references is not None:
        keywords.append(f"json_schema_extra={_extra_payload(references)}")

    compact = f"    {field_contract.name}: {annotation.compact} = Field({', '.join(keywords)})"
    if annotation.lines is None and len(compact) <= _MAX_SOURCE_LINE:
        return [compact]

    lines = _render_annotation_assignment(field_contract, " = Field(")
    if spec.default_none:
        lines.append("        default=None,")
    if spec.alias is not None:
        lines.extend(_render_string_keyword("alias", spec.alias))
    if references is not None:
        lines.extend(_render_extra_keyword(references))
    lines.append("    )")
    return lines


def _render_field(field_contract: _SourceField) -> list[str]:
    """Render one model field using its precomputed ``_FieldRenderSpec``."""
    match field_contract.spec:
        case _RequiredFieldSpec(kind="required"):
            return _render_annotation_assignment(field_contract, "")
        case _NullableDefaultFieldSpec(kind="nullable_default"):
            annotation = field_contract.annotation
            compact = f"    {field_contract.name}: {annotation.compact} = None"
            return (
                [compact]
                if annotation.lines is None and len(compact) <= _MAX_SOURCE_LINE
                else _render_annotation_assignment(field_contract, " = None")
            )
        case _ExplicitFieldSpec(kind="explicit") as spec:
            return _render_explicit_field(field_contract, spec)


def render_pydantic_source(contracts: tuple[TypeContract, ...]) -> str:
    """Render deterministic importable Pydantic v2 source from shared contracts."""
    context = _SourceContext(
        reference_names=MappingProxyType(
            {
                contract.concept_type: _pydantic_model_name(
                    contract.model_name, (contract.concept_type,)
                )
                for contract in contracts
            }
        )
    )
    for contract in contracts:
        _collect_source_model(
            contract.model_name,
            contract.root,
            path=(contract.concept_type,),
            context=context,
        )

    lines = _render_imports(
        context.imports,
        has_models=bool(context.models),
        postponed=bool(context.needs_rebuild),
    )
    for model in context.models:
        lines.extend(["", "", f"class {model.name}(BaseModel):"])
        lines.extend(
            [
                '    """Generated Pydantic model for one OKF contract object."""',
                "",
                '    model_config = ConfigDict(extra="allow")',
            ]
        )
        if model.fields:
            lines.append("")
            for field_contract in model.fields:
                lines.extend(_render_field(field_contract))
    lines.extend(_render_rebuilds(context))
    return "\n".join(lines).rstrip() + "\n"


def _render_rebuilds(context: _SourceContext) -> list[str]:
    """Resolve forward/cyclic references once every class exists."""
    if not context.needs_rebuild:
        return []
    names = [model.name for model in context.models if model.name in context.needs_rebuild]
    return ["", "", *(f"{name}.model_rebuild()" for name in sorted(names))]


__all__ = [
    "PydanticFieldName",
    "PydanticModelNameRegistry",
    "build_dynamic_pydantic_models",
    "pydantic_field_name",
    "render_pydantic_source",
]
