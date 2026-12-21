---
type: Release Note
title: Explicit state machines across TypeScript and TypeScript-DuckDB
---

Eliminates remaining implicit state machines, silent coercions, and case-sensitivity/catalog bugs across `@franklinbaldo/okf-parser`, `@franklinbaldo/okf-parser-duckdb`, and shared `conformance/schema-inference.json`:

- **`conformance/schema-inference.json` & `lexemes.ts`**: Added mixed `date` + `datetime` cast conformance case and exported `canClassifyValue`.
- **`digests.ts` & `core.ts`**: Rejected non-plain objects and `undefined` values in `canonicalJson`, rejected non-string YAML frontmatter mapping keys via `mapAsMap: true`, exported `parseFrontmatterBlock`, fixed `resolveLocalTarget` `".."` check, stripped `.okfignore` UTF-8 BOM, backtracked invalid glob character ranges, tracked `byteLength` in `ReadUtf8Result`, added explicit `SpecPolicy` in `checkBundle`, and required both endpoints in `graphEdges`.
- **`git-commit.ts`**: Parsed envelope metadata directly with `parseFrontmatterBlock` (preventing delimiter desynchronization on `"--- "`), used `Object.hasOwn`, and tightened `formatGitCommitMessage` subject/metadata/body checks.
- **`rust-core.ts`**: Ignored blank `OKF_CORE`, validated `abortGraceMs`, closed the abort spawn race, and replaced unchecked casts with strict runtime validators for `rustLoadBundle` and `rustMarkdownFactsBatch`.
- **`type-specs.ts`, `ingestion.ts`, `formatting.ts`**: Validated spec template containment upfront and restricted `isFile` catch to `ENOENT`/`ENOTDIR`, validated ingestion capabilities and preserved invalid UTF-8 byte lengths, rejected trailing-colon simple frontmatter scalars, handled BOM in `safeFormatPathText`, and added freshness check + atomic rename with rollback in `formatPath`.
- **`schema.ts`, `cli.ts`, `mcp.ts`, `mcp-cli.ts`**: Validated `zodImport` and decimal precision/scale, folded declared column names case-insensitively, propagated nested list nullability recursively, wrapped `parseArgs` errors cleanly, rejected blank CLI/MCP paths, validated structured MCP JSON objects, and closed the `connecting` → `closing` shutdown race.
- **`typescript-duckdb`**: Added catalog-qualified case-insensitive relation/view helpers, loaded bundles before opening `.duckdb` files, enforced upfront `specTemplate` and decimal catalog checks, eliminated declaration read TOCTOU, aligned `RawCarrier` (`scalar_text`/`flat_list_text`/`structured_json`) with `okf-db`, preserved comments case-insensitively, validated session schema names upfront, and parsed CLI options sequentially with `--` and `--flag=value` support.
