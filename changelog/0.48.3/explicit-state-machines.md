---
type: Release Note
title: Make implicit state machines explicit across Rust, Python, TypeScript, skills, and release tooling
---

- Replaced implicit boolean flags, nullable cross-field combinations, and ad-hoc scanner modes with explicit enums, typestates, RAII guards, and discriminated unions across `okf-engine`, `okf-db`, `duckdb-extension`, `rust-core`, `okf_parser`, `@franklinbaldo/okf-parser`, `@franklinbaldo/okf-parser-duckdb`, `skills/codebase-to-okf`, and the release/CI scripts.
- Fixed active state-machine bugs uncovered during the audit, including BOM frontmatter handling in formatting, `RawDocument::with_body` bare-CR doubling, `edit_concept` double-staging/TOCTOU, non-atomic write/import/scaffold rollbacks, `apply` undeclared list-field contract bypasses, DuckDB `TimeZone` error masking and session leaks, duplicate foreign-key detection and embedded GraphQL/Zod 1:N projections, inverted `forward_referenced` Pydantic rebuilds, `NativeResponse` and `schema_bundle` validation gaps, `codebase-to-okf` ambiguous import resolution and same-line AST collisions, mixed `date`/`datetime` TypeScript lexeme casts, `.okfignore` lexer escaping, and resumable release preflight/publish gates.
- Unified `apply` and `import` preview-token validation across `okf-db`, `rust-core`, and `okf_parser` so passing `expected_preview_token` without `write=true` is rejected consistently upfront.
