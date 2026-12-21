---
type: Documentation
title: okf-parser for TypeScript
description: Zero-dependency TypeScript shell over the Rust okf-core engine
---

# okf-parser for TypeScript

Zero-dependency ESM TypeScript shell over the Rust `okf-core` engine. Like the
Python package, it has no portable JS/TS fallback implementation: every operation
delegates directly to the release-matched native binary installed via the
platform `@franklinbaldo/okf-parser-native-*` companion package (or `OKF_CORE`
/ `PATH`).

```bash
npm install @franklinbaldo/okf-parser
npx okf-parser-ts check ./knowledge
```

```ts
import { checkBundle, exportZod, parseDocumentContent } from "@franklinbaldo/okf-parser";

const parsed = await parseDocumentContent(`---\ntype: Reference\ncount: 0012\n---\n`);
const report = await checkBundle("./knowledge");
const zod = await exportZod("./knowledge", { inferTypes: true });
```

Supported native companion platforms: `linux-x64`, `linux-arm64`, `darwin-x64`,
`darwin-arm64`, and `win32-x64`.

## Requiring a specification per type

```bash
npx okf-parser-ts check ./knowledge --require-spec ".okf/specs/{slug}.md"
npx okf-parser-ts check ./knowledge --require-spec ".okf/specs/{slug}.md" --normative-spec
```

```ts
const report = await checkBundle("./knowledge", { requireSpec: ".okf/specs/{slug}.md" });
```

Missing documents are `OKF010` warnings unless `--normative-spec` promotes them
to errors.

## Markdown formatting

Formatting is read-only unless `--write` is explicit:

```bash
npx --package @franklinbaldo/okf-parser okf-parser-ts format ./knowledge
npx --package @franklinbaldo/okf-parser okf-parser-ts format ./knowledge --write
```

```ts
import { formatMarkdown, formatPath } from "@franklinbaldo/okf-parser";

const canonical = await formatMarkdown("# Heading\n\n-   item\n");
const report = await formatPath("./knowledge", { write: true });
```

## MCP server

`okf-parser-ts-mcp` launches `okf-core serve` directly (10 read-only tools by
default; pass `--allow-write` to enable the 5 commit tools):

```bash
npx --package @franklinbaldo/okf-parser okf-parser-ts-mcp
```

Applications embedding or launching the server from Node can import the launcher:

```ts
import { spawnMcpServer } from "@franklinbaldo/okf-parser/mcp";

const child = spawnMcpServer();
```

## DuckDB SQL and export

DuckDB querying, export, declared schema inspection, and relational schema
inspection run directly through `okf-core` — no separate adapter package or
native Node binding is needed:

```ts
import { exportDuckDb, sql } from "@franklinbaldo/okf-parser";

await exportDuckDb("./knowledge", { database: "knowledge.duckdb" });
const result = await sql("./knowledge", "SELECT concept_id, concept_type FROM concepts");
```
