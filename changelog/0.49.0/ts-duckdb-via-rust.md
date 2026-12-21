---
type: Release Note
title: TypeScript DuckDB via Rust core and removal of typescript-duckdb
---

Moves TypeScript DuckDB SQL querying, database export, declared schema inspection, and relational schema inspection directly into `@franklinbaldo/okf-parser` over the Rust `okf-core` JSON protocol and removes the separate `typescript-duckdb` (`@franklinbaldo/okf-parser-duckdb`) package.

- **Protocol helper (`typescript/src/rust-core.ts`)**: Exported `NATIVE_PROTOCOL_VERSION`, `ProtocolErrorKind`, `requireRustCore`, and `callRustProtocol` with strict protocol-1 envelope validation and typed error mapping.
- **DuckDB module (`typescript/src/duckdb.ts`)**: Added zero-dependency `sql`, `sqlResultToObjects`, `exportDuckDb`, `parseDeclaredSchema`, `parseRelationalSchema`, and their typed error classes backed by `__sql`, `__export-duckdb`, `__declared-schema`, and `__relational-schema`; updated `capabilityManifest.capabilities.duckdb` to `"stable"`.
- **Removed `typescript-duckdb`**: Deleted `@franklinbaldo/okf-parser-duckdb` and removed it from `sync_versions.py`, `release_contract.py`, `ci.yml`, `publish.yml`, `release-dry-run.yml`, and `docs/releasing.md` (keeping legacy optional `npm-duckdb` manifest parsing in `registry_state.py`).
- **CI integration**: Downloaded the compiled `ci-okf-core-linux-x64` binary before running TypeScript tests (`OKF_CORE_TEST_BIN`) and verified `exportDuckDb` and `sql` in the clean-consumer smoke test with `PATH=""` and `OKF_CORE` unset.
