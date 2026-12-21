---
type: Release Note
title: Harden explicit state machines in okf-db and duckdb-extension
---

Eliminates implicit state machines, undefined behavior, and case-sensitivity bugs across `okf-db` and `duckdb-extension`:

- **`duckdb-extension`**: Replaced raw `&mut [bool]` writes with bounds-checked raw-byte writes, guarded `bind`/`init`/`func` with `catch_unwind` and NUL-byte sanitization, rejected missing/NULL root arguments explicitly, and replaced the `AtomicUsize` sentinel with `Mutex<ScanState>`.
- **`okf-db` (`catalog`, `export`, `typed`)**: Added atomic `DecimalParams`, `RawCarrier` (fixing `JSON` and nested list materialization), case-insensitive schema/table/comment resolution with view collision handling, strict `TzSetting` handling, exclusive `ExportTx`, and pre-open `plan_typed_tables`.
- **`okf-db` (`apply`, `infer`, `query`, `relational`, `source`, `import`)**: Restricted `WritableList` to safe flat lists, prevented `TEMP TABLE`/`VIEW` shadowing, validated structured final columns, tracked case collisions, switched `query` to recursive `EncodeType` + `TemporalValue` + UTC + `TIME '24:00:00'` + `div_euclid`, joined relational constraints on OIDs, single-scanned sources in UTC normalizing JSON `null`, and added exclusive `WriteDisposition::CreateNew` with step-by-step directory rollback.
- **`okf-db` (`schema/*`)**: Added per-value `can_classify_value`, split `DeclaredScalar`/`DeclaredList`, propagated nested list nullability, folded declared columns case-insensitively, reused `discover_declared_schemas`, validated embedded targets eagerly, escaped JSON Pointer `$ref` segments, and reserved built-in GraphQL SDL type names.
