---
type: Release Note
title: Zero-dependency Rust-only TypeScript shell
---

Rewrites `@franklinbaldo/okf-parser` as a zero-dependency ESM shell over the Rust `okf-core` binary, removing all pure-TypeScript engine implementations, runtime npm dependencies, and portable fallbacks.

- **Zero runtime dependencies**: Removed `@modelcontextprotocol/sdk`, `markdown-it`, `mdast-util-*`, `micromark-extension-*`, `yaml`, and `zod` (plus `@types/markdown-it` and `@types/unist`) from `typescript/package.json` and pruned `typescript/package-lock.json` while keeping all five platform `optionalDependencies`.
- **Rust-only TypeScript modules**: Rewrote `rust-core.ts`, `core.ts`, `formatting.ts`, `git-commit.ts`, `schema.ts`, `ingestion.ts`, `cli.ts`, `mcp.ts`, `mcp-cli.ts`, and `index.ts` to delegate exclusively to `okf-core` (throwing `RustCoreError` when no binary is found) and deleted `digests.ts`, `lexemes.ts`, `type-specs.ts`, and `engine.ts`.
- **CLI & MCP launchers**: `okf-parser-ts` forwards directly to `okf-core` and `okf-parser-ts-mcp` forwards to `okf-core serve` (10 read-only tools; 15 with `--allow-write`). Rewrote `smoke-mcp-stdio.mjs` with zero external imports.
- **Conformance & benchmarks**: Removed the resolved `link-raw-target-is-literal` upstream divergence block (both Python and TypeScript now preserve literal `"ação.md"` via Rust), updated `benchmarks/typescript-parser.mjs` to measure the Rust-backed shell, and updated CI/dry-run workflows to assert clean `RustCoreError` failure when optional native companions are omitted.
- **Docs**: Updated `README.md`, `README.pypi.md`, `docs/native-engine.md`, and `typescript/README.md`.
