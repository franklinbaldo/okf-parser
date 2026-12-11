"""Tests for RFC 0018 `--refs=embed`: references emitted by sibling name."""

from __future__ import annotations

import json
from typing import TYPE_CHECKING

import pytest
from pydantic import BaseModel

from okf_parser.schema_contract import RefNode
from okf_parser.schema_export import (
    SchemaExportError,
    build_schema_contracts,
    export_json_schema,
    export_pydantic_source,
    export_zod_schema,
)
from okf_parser.service import schema_bundle

if TYPE_CHECKING:
    from pathlib import Path

SINGLE_COLUMN_SQL = """
CREATE TABLE "Regra" (
    nome VARCHAR UNIQUE
);
CREATE TABLE "Fundamentacao" (
    id VARCHAR PRIMARY KEY,
    regra VARCHAR REFERENCES "Regra"(nome)
);
"""

# DuckDB cannot express a two-table cycle in DDL (no `ALTER TABLE ADD FOREIGN
# KEY`), and a self-reference is the minimal cycle anyway: a schema that must
# name itself is exactly the case a structural inline cannot survive.
CYCLIC_SQL = """
CREATE TABLE "Processo" (
    cnj VARCHAR PRIMARY KEY,
    apenso_de VARCHAR REFERENCES "Processo"(cnj)
);
"""

COMPOSITE_SQL = """
CREATE TABLE "Publicacao" (
    fonte VARCHAR,
    source_id VARCHAR,
    PRIMARY KEY (fonte, source_id)
);
CREATE TABLE "Evento" (
    id VARCHAR PRIMARY KEY,
    publicacao_fonte VARCHAR,
    publicacao_source_id VARCHAR,
    FOREIGN KEY (publicacao_fonte, publicacao_source_id)
        REFERENCES "Publicacao"(fonte, source_id)
);
"""


def _write(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def _concept(concept_type: str, **fields: str) -> str:
    lines = ["---", f"type: {concept_type}"]
    lines.extend(f"{name}: {value}" for name, value in fields.items())
    lines.extend(["---", ""])
    return "\n".join(lines)


@pytest.fixture
def bundle(tmp_path: Path) -> Path:
    _write(tmp_path / "regra.md", _concept("Regra", nome="regra-a"))
    _write(tmp_path / "fund.md", _concept("Fundamentacao", id="f1", regra="regra-a"))
    _write(tmp_path / "okf.schema.sql", SINGLE_COLUMN_SQL)
    return tmp_path


@pytest.fixture
def cyclic_bundle(tmp_path: Path) -> Path:
    # the root process has no parent, which makes `apenso_de` optional — a
    # required self-reference would demand an infinitely nested document
    _write(tmp_path / "raiz.md", _concept("Processo", cnj="1"))
    _write(tmp_path / "apenso.md", _concept("Processo", cnj="2", apenso_de="1"))
    _write(tmp_path / "okf.schema.sql", CYCLIC_SQL)
    return tmp_path


@pytest.fixture
def composite_bundle(tmp_path: Path) -> Path:
    _write(tmp_path / "pub.md", _concept("Publicacao", fonte="djen", source_id="123"))
    _write(
        tmp_path / "evento.md",
        _concept("Evento", id="e1", publicacao_fonte="djen", publicacao_source_id="123"),
    )
    _write(tmp_path / "okf.schema.sql", COMPOSITE_SQL)
    return tmp_path


def test_embed_marks_the_reference_as_embedded(bundle: Path) -> None:
    contracts = build_schema_contracts(
        str(bundle), relational_schema="okf.schema.sql", refs="embed"
    )
    [fundamentacao] = [item for item in contracts if item.concept_type == "Fundamentacao"]
    [regra] = [item for item in fundamentacao.root.fields if item.name == "regra"]

    assert isinstance(regra.value, RefNode)
    assert regra.value.embedded


def test_json_schema_emits_a_ref_into_defs(bundle: Path) -> None:
    exported = export_json_schema(str(bundle), relational_schema="okf.schema.sql", refs="embed")

    assert set(exported["defs"]) == {"Fundamentacao", "Regra"}
    regra = exported["schemas"]["Fundamentacao"]["properties"]["regra"]
    assert regra["$ref"] == "#/$defs/Regra"


def test_json_schema_keeps_the_reference_metadata_when_embedded(bundle: Path) -> None:
    exported = export_json_schema(str(bundle), relational_schema="okf.schema.sql", refs="embed")
    regra = exported["schemas"]["Fundamentacao"]["properties"]["regra"]

    assert regra["x-okf-references"]["type"] == "Regra"


def test_zod_emits_the_sibling_variable(bundle: Path) -> None:
    source = export_zod_schema(str(bundle), relational_schema="okf.schema.sql", refs="embed")

    assert '"regra": RegraSchema' in source
    # the referenced schema has to be declared before the schema that uses it
    assert source.index("export const RegraSchema") < source.index(
        "export const FundamentacaoSchema"
    )


def test_zod_closes_a_cycle_with_lazy(cyclic_bundle: Path) -> None:
    source = export_zod_schema(str(cyclic_bundle), relational_schema="okf.schema.sql", refs="embed")

    assert "z.lazy(() =>" in source
    assert source.count("z.lazy(() =>") == 1


def test_pydantic_emits_a_forward_reference_and_rebuilds(cyclic_bundle: Path) -> None:
    source = export_pydantic_source(
        str(cyclic_bundle), relational_schema="okf.schema.sql", refs="embed"
    )

    assert "from __future__ import annotations" in source
    assert "model_rebuild()" in source


def test_pydantic_annotates_the_referenced_model(bundle: Path) -> None:
    source = export_pydantic_source(str(bundle), relational_schema="okf.schema.sql", refs="embed")

    assert "regra: Regra" in source


def test_embedding_a_composite_key_is_refused(composite_bundle: Path) -> None:
    with pytest.raises(SchemaExportError, match="composite"):
        build_schema_contracts(
            str(composite_bundle), relational_schema="okf.schema.sql", refs="embed"
        )


def test_composite_key_is_still_fine_in_key_mode(composite_bundle: Path) -> None:
    exported = export_json_schema(str(composite_bundle), relational_schema="okf.schema.sql")

    assert "x-okf-references" in json.dumps(exported["schemas"]["Evento"])


def test_key_mode_output_is_unchanged_by_the_new_flag(bundle: Path) -> None:
    default = export_json_schema(str(bundle), relational_schema="okf.schema.sql")
    explicit = export_json_schema(str(bundle), relational_schema="okf.schema.sql", refs="key")

    assert default == explicit
    assert "defs" not in default


def test_embed_without_a_relational_schema_is_refused(bundle: Path) -> None:
    with pytest.raises(SchemaExportError, match="relational schema"):
        build_schema_contracts(str(bundle), refs="embed")


def test_generated_pydantic_source_with_a_cycle_imports_and_validates(
    cyclic_bundle: Path, tmp_path: Path
) -> None:
    source = export_pydantic_source(
        str(cyclic_bundle), relational_schema="okf.schema.sql", refs="embed"
    )
    module_path = tmp_path / "generated_models.py"
    module_path.write_text(source, encoding="utf-8")
    namespace: dict[str, object] = {}

    exec(compile(source, str(module_path), "exec"), namespace)  # noqa: S102 — generated by us

    model = namespace["ProcessoConcept"]
    assert isinstance(model, type)
    assert issubclass(model, BaseModel)
    instance = model.model_validate(
        {"type": "Processo", "cnj": "2", "apenso_de": {"type": "Processo", "cnj": "1"}}
    )
    dumped = instance.model_dump()
    assert dumped["apenso_de"]["cnj"] == "1"


def test_cli_schema_accepts_the_refs_flag(bundle: Path) -> None:
    payload = schema_bundle(str(bundle), "json", relational_schema="okf.schema.sql", refs="embed")

    assert isinstance(payload, dict)
    assert "defs" in payload


def test_generated_pydantic_source_with_forward_reference_compiles_and_validates(
    bundle: Path, tmp_path: Path
) -> None:
    source = export_pydantic_source(str(bundle), relational_schema="okf.schema.sql", refs="embed")
    assert "FundamentacaoConcept.model_rebuild()" in source
    assert "RegraConcept.model_rebuild()" not in source

    module_path = tmp_path / "forward_models.py"
    module_path.write_text(source, encoding="utf-8")
    namespace: dict[str, object] = {}

    exec(compile(source, str(module_path), "exec"), namespace)  # noqa: S102 — generated by us

    fundamentacao = namespace["FundamentacaoConcept"]
    regra = namespace["RegraConcept"]
    assert isinstance(fundamentacao, type)
    assert issubclass(fundamentacao, BaseModel)
    assert isinstance(regra, type)
    assert issubclass(regra, BaseModel)
    assert fundamentacao.__pydantic_complete__ is True

    instance = fundamentacao.model_validate(
        {
            "type": "Fundamentacao",
            "id": "f1",
            "regra": {"type": "Regra", "nome": "regra-a"},
        }
    )
    dumped = instance.model_dump()
    assert dumped["regra"]["nome"] == "regra-a"


def test_dynamic_pydantic_models_resolve_embedded_forward_references(bundle: Path) -> None:
    from okf_parser.schema_export import build_pydantic_models  # noqa: PLC0415

    forward_models = build_pydantic_models(
        str(bundle), relational_schema="okf.schema.sql", refs="embed"
    )
    fundamentacao = forward_models["Fundamentacao"]
    regra = forward_models["Regra"]
    assert fundamentacao.__pydantic_complete__ is True
    assert regra.__pydantic_complete__ is True
    assert fundamentacao.model_fields["regra"].annotation is regra
    validated = fundamentacao.model_validate(
        {"type": "Fundamentacao", "id": "f1", "regra": {"type": "Regra", "nome": "regra-a"}}
    )
    assert validated.model_dump()["regra"]["nome"] == "regra-a"


def test_dynamic_pydantic_models_resolve_embedded_cyclic_references(cyclic_bundle: Path) -> None:
    from okf_parser.schema_export import build_pydantic_models  # noqa: PLC0415

    cyclic_models = build_pydantic_models(
        str(cyclic_bundle), relational_schema="okf.schema.sql", refs="embed"
    )
    processo = cyclic_models["Processo"]
    assert processo.__pydantic_complete__ is True
    assert processo.model_fields["apenso_de"].annotation is processo
    cyclic = processo.model_validate(
        {"type": "Processo", "cnj": "2", "apenso_de": {"type": "Processo", "cnj": "1"}}
    )
    assert cyclic.model_dump()["apenso_de"]["cnj"] == "1"


def test_nested_object_embedded_forward_reference_rebuilds_nested_and_outer_models() -> None:
    from okf_parser.pydantic_projection import (  # noqa: PLC0415
        build_dynamic_pydantic_models,
        render_pydantic_source,
    )
    from okf_parser.schema_contract import (  # noqa: PLC0415
        FieldContract,
        LiteralNode,
        ObjectNode,
        ScalarNode,
        TypeContract,
    )

    contracts = (
        TypeContract(
            concept_type="Fundamentacao",
            model_name="FundamentacaoConcept",
            root=ObjectNode(
                (
                    FieldContract(
                        "type", required=True, nullable=False, value=LiteralNode("Fundamentacao")
                    ),
                    FieldContract(
                        "details",
                        required=True,
                        nullable=False,
                        value=ObjectNode(
                            (
                                FieldContract(
                                    "regra",
                                    required=True,
                                    nullable=False,
                                    value=RefNode(
                                        concept_type="Regra",
                                        columns=("regra",),
                                        referenced_columns=("nome",),
                                        position=0,
                                        value=ScalarNode("string"),
                                        embedded=True,
                                    ),
                                ),
                            )
                        ),
                    ),
                )
            ),
        ),
        TypeContract(
            concept_type="Regra",
            model_name="RegraConcept",
            root=ObjectNode(
                (
                    FieldContract(
                        "type", required=True, nullable=False, value=LiteralNode("Regra")
                    ),
                    FieldContract(
                        "nome", required=True, nullable=False, value=ScalarNode("string")
                    ),
                )
            ),
        ),
    )

    source = render_pydantic_source(contracts)
    assert "FundamentacaoConceptDetailsStructure.model_rebuild()" in source
    assert "FundamentacaoConcept.model_rebuild()" in source
    namespace: dict[str, object] = {}
    exec(compile(source, "<nested-forward>", "exec"), namespace)  # noqa: S102
    outer = namespace["FundamentacaoConcept"]
    nested = namespace["FundamentacaoConceptDetailsStructure"]
    assert isinstance(outer, type)
    assert issubclass(outer, BaseModel)
    assert isinstance(nested, type)
    assert issubclass(nested, BaseModel)
    assert nested.__pydantic_complete__ is True
    assert outer.__pydantic_complete__ is True
    assert (
        outer.model_validate(
            {"type": "Fundamentacao", "details": {"regra": {"type": "Regra", "nome": "r1"}}}
        ).model_dump()["details"]["regra"]["nome"]
        == "r1"
    )

    dynamic = build_dynamic_pydantic_models(contracts)["Fundamentacao"]
    assert dynamic.__pydantic_complete__ is True
    assert (
        dynamic.model_validate(
            {"type": "Fundamentacao", "details": {"regra": {"type": "Regra", "nome": "r1"}}}
        ).model_dump()["details"]["regra"]["nome"]
        == "r1"
    )
