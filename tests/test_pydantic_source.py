"""Pydantic source generation and shared naming-policy regressions."""

from __future__ import annotations

from datetime import datetime
from decimal import Decimal
from pathlib import Path
from typing import Any, cast
from uuid import UUID

import pytest
from pydantic import BaseModel, ValidationError

from okf_parser.schema_contract import SchemaNameCollisionError
from okf_parser.schema_export import build_pydantic_models, export_pydantic_source
from okf_parser.service import schema_bundle


def _write_concept(path: Path, frontmatter: str) -> None:
    path.write_text(f"---\n{frontmatter}---\nBody\n", encoding="utf-8")


def _source_model(source: str, name: str) -> type[BaseModel]:
    namespace: dict[str, Any] = {}
    code = compile(source, "<generated-okf-models>", "exec", dont_inherit=True)
    exec(code, namespace)  # noqa: S102
    return cast("type[BaseModel]", namespace[name])


def test_pydantic_source_happy_path_is_deterministic_and_importable(tmp_path: Path) -> None:
    _write_concept(
        tmp_path / "registro.md",
        "type: Registro\nvalor: '12.34'\nid_externo: '550e8400-e29b-41d4-a716-446655440000'\n",
    )
    spec = tmp_path / "docs" / "types" / "registro.schema.sql"
    spec.parent.mkdir(parents=True)
    spec.write_text(
        'CREATE TABLE "Registro" (valor DECIMAL(18, 4), id_externo UUID);',
        encoding="utf-8",
    )

    first = export_pydantic_source(str(tmp_path), spec_template="docs/types/{slug}.md")
    second = export_pydantic_source(str(tmp_path), spec_template="docs/types/{slug}.md")
    via_service = schema_bundle(str(tmp_path), "pydantic", spec_template="docs/types/{slug}.md")
    expected = (Path(__file__).parent / "fixtures" / "pydantic_generated.py").read_text(
        encoding="utf-8"
    )

    assert first == second == via_service == expected

    model = _source_model(first, "RegistroConcept")
    value = model.model_validate(
        {
            "type": "Registro",
            "valor": "12.34",
            "id_externo": "550e8400-e29b-41d4-a716-446655440000",
            "extension": "preserved",
        }
    )
    dumped = value.model_dump()
    assert dumped["valor"] == Decimal("12.34")
    assert dumped["id_externo"] == UUID("550e8400-e29b-41d4-a716-446655440000")
    assert value.model_extra == {"extension": "preserved"}


def test_declared_temporal_and_list_types_render_in_source(tmp_path: Path) -> None:
    _write_concept(
        tmp_path / "evento.md",
        "type: Evento\nlocal_em: '2026-08-07T09:30:00'\n"
        "instante: '2026-08-07T13:30:00Z'\ncodigos: [1, 2]\n",
    )
    spec = tmp_path / "docs" / "types" / "evento.schema.sql"
    spec.parent.mkdir(parents=True)
    spec.write_text(
        'CREATE TABLE "Evento" (local_em TIMESTAMP, instante TIMESTAMPTZ, codigos BIGINT[]);',
        encoding="utf-8",
    )

    source = export_pydantic_source(str(tmp_path), spec_template="docs/types/{slug}.md")

    assert "codigos: list[int]" in source
    assert "instante: datetime" in source
    assert "local_em: datetime" in source

    model = _source_model(source, "EventoConcept")
    value = model.model_validate(
        {
            "type": "Evento",
            "local_em": "2026-08-07T09:30:00",
            "instante": "2026-08-07T13:30:00Z",
            "codigos": [1, 2],
        }
    )
    dumped = value.model_dump()
    assert dumped["codigos"] == [1, 2]
    assert isinstance(dumped["local_em"], datetime)
    assert isinstance(dumped["instante"], datetime)


def test_nested_models_are_children_first_and_need_no_rebuild(tmp_path: Path) -> None:
    _write_concept(tmp_path / "x.md", "type: X\nprofile:\n  name: Alice\n")

    source = export_pydantic_source(str(tmp_path))
    nested = "class XConceptProfileStructure(BaseModel):"
    outer = "class XConcept(BaseModel):"

    assert source.index(nested) < source.index(outer)

    model = _source_model(source, "XConcept")
    value = model.model_validate({"type": "X", "profile": {"name": "Alice"}})
    assert value.model_dump()["profile"]["name"] == "Alice"


def test_dynamic_and_source_models_share_automatic_alias_policy(tmp_path: Path) -> None:
    _write_concept(
        tmp_path / "odd.md",
        "type: Odd\n_private: value\n__custom__: value\n__pydantic_extra__: value\n"
        "model_dump: value\nclass: value\ncustomer-id: value\n",
    )

    dynamic = build_pydantic_models(str(tmp_path))["Odd"]
    generated = _source_model(export_pydantic_source(str(tmp_path)), "OddConcept")

    expected = {
        "private_": "_private",
        "custom_": "__custom__",
        "pydantic_extra_": "__pydantic_extra__",
        "field_model_dump": "model_dump",
        "class_": "class",
        "customer_id": "customer-id",
    }
    for model in (dynamic, generated):
        aliases = {name: field.alias for name, field in model.model_fields.items()}
        for name, alias in expected.items():
            assert aliases[name] == alias
        value = model.model_validate(
            {
                "type": "Odd",
                "_private": "value",
                "__custom__": "value",
                "__pydantic_extra__": "value",
                "model_dump": "value",
                "class": "value",
                "customer-id": "value",
            }
        )
        assert value.model_dump()["private_"] == "value"
        with pytest.raises(ValidationError):
            model.model_validate(
                {
                    "type": "Odd",
                    "_private": None,
                    "__custom__": "value",
                    "__pydantic_extra__": "value",
                    "model_dump": "value",
                    "class": "value",
                    "customer-id": "value",
                }
            )


def test_optional_non_nullable_accepts_omission_but_rejects_null(tmp_path: Path) -> None:
    _write_concept(tmp_path / "one.md", "type: Pessoa\napelido: presente\n")
    _write_concept(tmp_path / "two.md", "type: Pessoa\n")

    dynamic = build_pydantic_models(str(tmp_path))["Pessoa"]
    generated = _source_model(export_pydantic_source(str(tmp_path)), "PessoaConcept")

    for model in (dynamic, generated):
        omitted = model.model_validate({"type": "Pessoa"})
        assert omitted.model_dump()["apelido"] is None
        with pytest.raises(ValidationError):
            model.model_validate({"type": "Pessoa", "apelido": None})


def test_field_alias_collision_fails_in_both_pydantic_projections(tmp_path: Path) -> None:
    _write_concept(tmp_path / "odd.md", "type: Odd\n_x: one\nx_: two\n")

    with pytest.raises(SchemaNameCollisionError, match="both map to Pydantic attribute 'x_'"):
        build_pydantic_models(str(tmp_path))
    with pytest.raises(SchemaNameCollisionError, match="both map to Pydantic attribute 'x_'"):
        export_pydantic_source(str(tmp_path))


def test_nested_model_name_collision_reports_both_structural_paths(tmp_path: Path) -> None:
    _write_concept(
        tmp_path / "x.md",
        "type: X\na:\n  structure_b:\n    value: one\na_structure:\n  b:\n    other: two\n",
    )

    for operation in (build_pydantic_models, export_pydantic_source):
        with pytest.raises(SchemaNameCollisionError) as caught:
            operation(str(tmp_path))
        message = str(caught.value)
        assert "'a' -> 'structure_b'" in message
        assert "'a_structure' -> 'b'" in message


def _write_adversarial_bundle(path: Path) -> tuple[str, str, str, str]:
    concept_type = "ExtremelyLongConceptType" + "Segment" * 18
    long_key = "customer-" + "identifier-" * 14 + "value"
    nested_key = "nested-" + "structure-" * 12 + "value"
    child_key = "child-" + "segment-" * 12 + "value"
    _write_concept(
        path / "adversarial.md",
        f"type: {concept_type}\n{long_key}: customer-123\n{nested_key}:\n  {child_key}: nested\n",
    )
    return concept_type, long_key, nested_key, child_key


def test_adversarial_names_and_literals_stay_canonical(tmp_path: Path) -> None:
    concept_type, long_key, nested_key, child_key = _write_adversarial_bundle(tmp_path)
    source = export_pydantic_source(str(tmp_path))
    expected = (Path(__file__).parent / "fixtures" / "pydantic_adversarial_generated.py").read_text(
        encoding="utf-8"
    )

    assert source == expected
    assert max(map(len, source.splitlines())) <= 100

    dynamic = build_pydantic_models(str(tmp_path))[concept_type]
    generated = _source_model(source, dynamic.__name__)
    assert len(dynamic.__name__) <= 40
    assert dynamic.__name__ == generated.__name__
    assert max(map(len, generated.model_fields)) <= 32

    value = generated.model_validate(
        {
            "type": concept_type,
            long_key: "customer-123",
            nested_key: {child_key: "nested"},
        }
    )
    customer_name = next(
        name for name, field in generated.model_fields.items() if field.alias == long_key
    )
    assert value.model_dump()[customer_name] == "customer-123"


def test_source_context_and_field_render_spec_enforce_invariants() -> None:
    from dataclasses import FrozenInstanceError  # noqa: PLC0415

    from okf_parser.pydantic_projection import _ExplicitFieldSpec, _SourceContext  # noqa: PLC0415

    with pytest.raises(TypeError):
        cast("Any", _SourceContext)()

    context = _SourceContext(reference_names={"Note": "NoteConcept"})
    with pytest.raises(FrozenInstanceError):
        setattr(context, "reference_names", {})  # noqa: B010

    with pytest.raises(ValueError, match="requires at least one"):
        _ExplicitFieldSpec(default_none=False)


def test_dangling_embedded_ref_raises_and_x_okf_references_emitted(tmp_path: Path) -> None:
    from okf_parser.pydantic_projection import (  # noqa: PLC0415
        SchemaReferenceError,
        build_dynamic_pydantic_models,
        render_pydantic_source,
    )
    from okf_parser.schema_contract import (  # noqa: PLC0415
        FieldContract,
        ObjectNode,
        RefNode,
        ScalarNode,
        TypeContract,
    )

    dangling = TypeContract(
        concept_type="Order",
        model_name="OrderConcept",
        root=ObjectNode(
            fields=(
                FieldContract(
                    name="type",
                    required=True,
                    nullable=False,
                    value=ScalarNode(kind="string"),
                ),
                FieldContract(
                    name="customer",
                    required=True,
                    nullable=False,
                    value=RefNode(
                        concept_type="MissingCustomer",
                        columns=("customer",),
                        referenced_columns=("id",),
                        position=0,
                        value=ScalarNode(kind="string"),
                        embedded=True,
                    ),
                ),
            )
        ),
    )
    with pytest.raises(SchemaReferenceError, match="MissingCustomer"):
        build_dynamic_pydantic_models((dangling,))
    with pytest.raises(SchemaReferenceError, match="MissingCustomer"):
        render_pydantic_source((dangling,))

    _write_concept(tmp_path / "customer.md", "type: Customer\nid: c1\n")
    _write_concept(tmp_path / "order.md", "type: Order\ncustomer_id: c1\n")
    rel = tmp_path / "rel.sql"
    rel.write_text(
        'CREATE TABLE "Customer" (id VARCHAR PRIMARY KEY); '
        'CREATE TABLE "Order" (customer_id VARCHAR REFERENCES "Customer"(id));',
        encoding="utf-8",
    )
    models = build_pydantic_models(str(tmp_path), relational_schema=str(rel))
    schema = models["Order"].model_json_schema()
    assert schema["properties"]["customer_id"]["x-okf-references"] == {
        "type": "Customer",
        "columns": ["customer_id"],
        "referencedColumns": ["id"],
        "position": 0,
    }
