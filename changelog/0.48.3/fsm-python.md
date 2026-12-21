---
type: Release Note
title: Make Python package state machines, wire contracts, and projections explicit
---

Eliminates remaining implicit state machines, silent option ignores, and loose wire validation across `src/okf_parser/`:

- **`rust_core.py` & `bundle.py`**: Added shared `normalize_exclude`, ignored blank `OKF_CORE`, unified subprocess execution in `_run_native` (wrapping `OSError`/`UnicodeDecodeError`), replaced loose facts payloads with strict `_FactsItem` + cardinality check, retained `Bundle._rust_core` across `sql()` and `search()`, added explicit `_DisabledSpec`/`_AdvisorySpec`/`_NormativeSpec` spec policy in `check_report`, and tightened `extra="forbid"` and count invariants.
- **`sql.py`**: Replaced whitespace-collapsing string slicing with a quote-aware recursive SQL type AST (`_SqlScalar`, `_SqlList`, `_SqlStruct`, `_SqlMap`, `_SqlUnion`), handled `TIMESTAMPTZ`/`TIME WITH TIME ZONE`, rejected negative/boolean `limit`, enforced `SqlResult` row widths, and added `extra="forbid"`.
- **`duckdb_types.py`, `schema_contract.py`, `declared_schema.py`, `pydantic_projection.py`**: Shared strict `WireLogicalType` validating family parity, added dataclass `__post_init__` invariants, rejected dangling embedded `RefNode` with `SchemaReferenceError` in both dynamic and source renderers, and emitted `x-okf-references` in dynamic Pydantic models.
- **`schema_export.py` & `service.py`**: Added `validate_schema_options` and discriminated target dispatch raising `SchemaExportError` on incompatible GraphQL/Zod/refs combinations; tightened `init_bundle` and `export_duckdb` response models and `exclude` checks.
- **`graphql_adapter.py`**: Stripped `concept_type` consistently, indexed typed tables case-insensitively, mapped non-finite floats to `None`, unwrapped keyed `RefNode` and explicitly coerced scalar values, rejected `bool` pagination, and read `ConceptRecord` attributes directly.
- **`ingestion.py`**: Stripped `type` during classification, eliminated TOCTOU double `stat()`+`read_bytes()`, replaced parallel mutable arrays with typed staged records, enforced `DocumentEnvelope` invariants, and rejected bare `str` for `exclude`.
- **`bundle_import.py`, `apply.py`, `edit.py`, `git_commit.py`, `search.py`, `parser.py`, `concepts.py`**: Added strict response models and upfront validation, enforced `GitCommitMessage` invariants, added `__parse` cardinality checks, and introduced explicit `_RefKind` lookup in `concepts.py`.
- **`models.py`, `formatting.py`, `graph.py`, `relational_schema.py`, `serialization.py`**: Tightened `Literal` fields, `extra="forbid"`, count/bounds invariants, `MappingProxyType` immutability on `OKFRepresentation.metadata` and `OKFDocument.frontmatter`, and `__render` cardinality checks.
