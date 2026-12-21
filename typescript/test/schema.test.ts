import { mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";

import { expect, test } from "vitest";

import {
  RustCoreError,
  SchemaCastError,
  SchemaExportError,
  SchemaNameCollisionError,
  compileTypeContracts,
  exportGraphql,
  exportJsonSchema,
  exportZod,
  type GraphqlSchemaOptions,
} from "../src/index.js";
import { ensureTestRustCore } from "./test-env.js";

ensureTestRustCore();

async function writeConcept(root: string, name: string, frontmatter: string): Promise<void> {
  await writeFile(path.join(root, name), `---\n${frontmatter}---\nBody\n`);
}

test("keeps requiredness, nullability, and list item nullability independent", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-schema-ts-"));
  await writeConcept(
    root,
    "one.md",
    "type: test_type\noptional_value: present\nnullable_value: null\nvalues: [null, 1]\n",
  );
  await writeConcept(
    root,
    "two.md",
    "type: test_type\nnullable_value: present\nvalues: [2]\n",
  );
  const report = await exportJsonSchema(root, { inferTypes: true });
  const schema = report.schemas.test_type as {
    readonly properties: Readonly<Record<string, Record<string, unknown>>>;
    readonly required: readonly string[];
  };
  expect(schema.required).not.toContain("optional_value");
  expect(schema.properties.optional_value?.type).toBe("string");
  expect(schema.required).toContain("nullable_value");
  expect(schema.properties.nullable_value?.anyOf).toEqual([
    { type: "string" },
    { type: "null" },
  ]);
  expect(schema.properties.values?.items).toEqual({
    anyOf: [{ type: "integer" }, { type: "null" }],
  });
  const zod = await exportZod(root, { inferTypes: true });
  expect(zod).toContain('"optional_value": z.string().optional()');
  expect(zod).toContain('"nullable_value": z.string().nullable()');
  expect(zod).toContain('"values": z.array(z.number().int().nullable())');
});

test("preserves Unicode names and rejects normalized collisions", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-names-ts-"));
  await writeConcept(root, "accent.md", "type: ação\n");
  await writeConcept(root, "japanese.md", "type: 日本\n");
  const zod = await exportZod(root);
  expect(zod).toContain("export const AçãoSchema =");
  expect(zod).toContain("export const 日本Schema =");

  const collision = await mkdtemp(path.join(tmpdir(), "okf-collision-ts-"));
  await writeConcept(collision, "hyphen.md", "type: a-o\n");
  await writeConcept(collision, "underscore.md", "type: a_o\n");
  await expect(exportJsonSchema(collision)).rejects.toBeInstanceOf(SchemaNameCollisionError);
});

test("returns contracts, GraphQL SDL, validates options before spawn, and enforces SchemaReport invariants", async () => {
  const { rm } = await import("node:fs/promises");
  const root = await mkdtemp(path.join(tmpdir(), "okf-contract-ts-"));
  try {
    await writeConcept(root, "one.md", "type: Note\nrank: 1\n");

    const contracts = await compileTypeContracts(root, { inferTypes: true });
    expect(contracts).toHaveLength(1);
    expect(contracts[0]).toMatchObject({ concept_type: "Note" });

    const sdl = await exportGraphql(root, { inferTypes: true });
    expect(sdl).toContain("type ");

    await expect(
      exportJsonSchema(root, { casts: ["invalid-cast-spec"] }),
    ).rejects.toBeInstanceOf(SchemaCastError);
    await expect(
      exportGraphql(root, { refs: "embed", rustCore: "/nonexistent/bin" } as unknown as GraphqlSchemaOptions),
    ).rejects.toBeInstanceOf(SchemaExportError);
    await expect(
      exportJsonSchema(root, { refs: "embed", rustCore: "/nonexistent/bin" }),
    ).rejects.toBeInstanceOf(SchemaExportError);

    const badCount = path.join(root, "bad-schema-count.sh");
    await writeFile(
      badCount,
      '#!/bin/sh\necho \'{"protocol":1,"result":{"root":"/tmp","total_types":2,"inferred_types":false,"casts":[],"schemas":{}}}\'\n',
      { mode: 0o755 },
    );
    await expect(exportJsonSchema(root, { rustCore: badCount })).rejects.toBeInstanceOf(
      RustCoreError,
    );

    await expect(
      exportGraphql(root, { refs: "key", rustCore: "/nonexistent/bin" } as unknown as GraphqlSchemaOptions),
    ).rejects.toBeInstanceOf(SchemaExportError);
    await expect(
      exportJsonSchema(root, { zodImport: "zod", rustCore: "/nonexistent/bin" } as unknown as Parameters<typeof exportJsonSchema>[1]),
    ).rejects.toBeInstanceOf(SchemaExportError);
    await expect(
      compileTypeContracts(root, { zodImport: "zod", rustCore: "/nonexistent/bin" } as unknown as Parameters<typeof compileTypeContracts>[1]),
    ).rejects.toBeInstanceOf(SchemaExportError);

    const defsWithoutEmbed = path.join(root, "defs-without-embed.sh");
    await writeFile(
      defsWithoutEmbed,
      '#!/bin/sh\necho \'{"protocol":1,"result":{"root":"/tmp","total_types":0,"inferred_types":false,"casts":[],"schemas":{},"defs":{}}}\'\n',
      { mode: 0o755 },
    );
    await expect(exportJsonSchema(root, { rustCore: defsWithoutEmbed })).rejects.toBeInstanceOf(
      RustCoreError,
    );

    const embedDir = await mkdtemp(path.join(tmpdir(), "okf-embed-ts-"));
    try {
      await writeConcept(embedDir, "author.md", "type: Author\nid: a1\n");
      await writeConcept(embedDir, "book.md", "type: Book\nid: b1\nauthor_id: a1\n");
      await writeFile(
        path.join(embedDir, "okf.schema.sql"),
        "CREATE TABLE Author (id VARCHAR PRIMARY KEY);\nCREATE TABLE Book (id VARCHAR PRIMARY KEY, author_id VARCHAR REFERENCES Author(id));\n",
      );
      const embedded = await exportJsonSchema(embedDir, {
        relationalSchema: "okf.schema.sql",
        refs: "embed",
      });
      expect(embedded.defs).toBeDefined();
      expect(Object.keys(embedded.defs ?? {}).sort()).toEqual(["Author", "Book"]);
      const bookJson = JSON.stringify(embedded.schemas.Book);
      expect(bookJson).toContain("#/$defs/Author");
    } finally {
      await rm(embedDir, { recursive: true, force: true });
    }

    const protoSchema = path.join(root, "proto-schema.sh");
    await writeFile(
      protoSchema,
      '#!/bin/sh\necho \'{"protocol":1,"result":{"root":"/tmp","total_types":1,"inferred_types":false,"casts":[],"schemas":{"__proto__":{"type":"object"}},"defs":{"__proto__":{"type":"object"}}}}\'\n',
      { mode: 0o755 },
    );
    const protoReport = await exportJsonSchema(root, {
      relationalSchema: "okf.schema.sql",
      refs: "embed",
      rustCore: protoSchema,
    });
    expect(Object.hasOwn(protoReport.schemas, "__proto__")).toBe(true);
    expect(Object.getPrototypeOf(protoReport.schemas)).toBe(Object.prototype);
    expect(Object.hasOwn(protoReport.defs ?? {}, "__proto__")).toBe(true);
    expect(Object.getPrototypeOf(protoReport.defs)).toBe(Object.prototype);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
