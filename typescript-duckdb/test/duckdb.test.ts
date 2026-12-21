import { mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

import { DuckDBConnection, DuckDBInstance } from "@duckdb/node-api";
import { afterEach, expect, test } from "vitest";
import { loadBundle } from "@franklinbaldo/okf-parser";
import type { DeclaredLogicalType } from "@franklinbaldo/okf-parser";

import {
  BundleExportError,
  DeclaredSchemaError,
  attachOkf,
  compileDeclaredBundleTypeContracts,
  compileDeclaredTypeContracts,
  exportDeclaredBundleJsonSchema,
  exportDeclaredJsonSchema,
  exportDuckDb,
  parseDeclaredSchema,
} from "../src/index.js";

const connections: DuckDBConnection[] = [];

afterEach(() => {
  for (const connection of connections.splice(0)) connection.closeSync();
});

async function bundle(): Promise<string> {
  const root = await mkdtemp(path.join(tmpdir(), "okf-parser-duckdb-"));
  await writeFile(
    path.join(root, "a.md"),
    "---\ntype: Node\nrelated: /b.md\n---\n[B](b.md)\n",
  );
  await writeFile(path.join(root, "b.md"), "---\ntype: Node\n---\n");
  return root;
}

async function count(connection: DuckDBConnection, table: string): Promise<number> {
  const reader = await connection.runAndReadAll(`SELECT count(*)::INTEGER FROM ${table}`);
  const value = reader.getRowsJS()[0]?.[0];
  if (typeof value !== "number") throw new TypeError(`unexpected count: ${String(value)}`);
  return value;
}

function logicalPayload(value: DeclaredLogicalType): Record<string, unknown> {
  switch (value.family) {
    case "decimal":
      return {
        sql: value.sql,
        family: value.family,
        precision: value.precision,
        scale: value.scale,
      };
    case "list":
      return {
        sql: value.sql,
        family: value.family,
        element: logicalPayload(value.element),
      };
    default:
      return {
        sql: value.sql,
        family: value.family,
      };
  }
}

test("materializes ordinary queryable tables", async () => {
  const root = await bundle();
  const connection = await DuckDBConnection.create();
  connections.push(connection);

  const report = await attachOkf(connection, root);

  expect(report).toMatchObject({
    schema: "okf",
    conformant: true,
    markdown_count: 2,
    concept_count: 2,
    link_count: 1,
    diagnostic_count: 0,
  });
  await expect(count(connection, "okf.concepts")).resolves.toBe(2);
  await expect(count(connection, "okf.links")).resolves.toBe(1);
  await expect(count(connection, "okf.reserved")).resolves.toBe(0);
  await expect(count(connection, "okf.diagnostics")).resolves.toBe(0);
});

test("rejects unsafe schema names", async () => {
  const root = await bundle();
  const connection = await DuckDBConnection.create();
  connections.push(connection);

  await expect(
    attachOkf(connection, root, { schema: 'okf"; DROP TABLE x; --' }),
  ).rejects.toThrow("invalid DuckDB schema name");
});

test("refuses collisions and overwrites only when explicit", async () => {
  const root = await bundle();
  const connection = await DuckDBConnection.create();
  connections.push(connection);
  await attachOkf(connection, root);

  await expect(attachOkf(connection, root)).rejects.toMatchObject({
    name: "BundleExportError",
    schemaName: "okf",
    tables: expect.arrayContaining(["concepts"]),
  } satisfies Partial<BundleExportError>);

  await expect(attachOkf(connection, root, { overwrite: true })).resolves.toMatchObject({
    concept_count: 2,
  });
  await expect(count(connection, "okf.concepts")).resolves.toBe(2);
});

test("exports a persistent database file", async () => {
  const root = await bundle();
  const directory = await mkdtemp(path.join(tmpdir(), "okf-parser-duckdb-file-"));
  const database = path.join(directory, "bundle.duckdb");

  const report = await exportDuckDb(root, { database });

  expect(report.database).toBe(path.resolve(database));
  const instance = await DuckDBInstance.create(database);
  const connection = await instance.connect();
  connections.push(connection);
  await expect(count(connection, "okf.concepts")).resolves.toBe(2);
});

test("executes trusted RFC 0006 SQL and projects DuckDB catalog types", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-parser-declared-ts-"));
  await writeFile(path.join(root, "one.md"), "---\ntype: Registro\nvalor: '12.34'\nid_externo: 550e8400-e29b-41d4-a716-446655440000\n---\n");
  const types = path.join(root, "docs", "types");
  await mkdir(types, { recursive: true });
  await writeFile(path.join(types, "registro.schema.sql"), `CREATE TABLE "Registro" (
    valor DECIMAL(18, 4),
    valores DECIMAL(18, 4)[],
    id_externo UUID,
    sequencia BIGINT,
    local_em TIMESTAMP,
    registrado_em TIMESTAMPTZ,
    dias INTEGER[]
  );`);

  const contracts = await compileDeclaredTypeContracts(root, { specTemplate: "docs/types/{slug}.md" });
  const fields = contracts[0]?.root.fields ?? [];
  expect(fields.find((field) => field.name === "valor")?.value).toMatchObject({
    declaredType: { sql: "DECIMAL(18,4)", family: "decimal", precision: 18, scale: 4 },
  });
  expect(fields.find((field) => field.name === "valores")?.value).toMatchObject({
    kind: "list",
    declaredType: {
      sql: "DECIMAL(18,4)[]",
      family: "list",
      element: { sql: "DECIMAL(18,4)", family: "decimal", precision: 18, scale: 4 },
    },
  });
  expect(fields.find((field) => field.name === "local_em")?.value).toMatchObject({
    kind: "scalar",
    scalar: "datetime",
    declaredType: { family: "timestamp" },
  });
  expect(fields.find((field) => field.name === "dias")?.value).toMatchObject({
    kind: "list", declaredType: { sql: "INTEGER[]", family: "list" },
  });

  const report = await exportDeclaredJsonSchema(root, { specTemplate: "docs/types/{slug}.md" });
  const properties = (report.schemas["Registro"] as { properties: Record<string, Record<string, unknown>> }).properties;
  expect(properties["id_externo"]).toMatchObject({ type: "string", format: "uuid", "x-okf-duckdb-type": "UUID" });
  expect(properties["registrado_em"]).toMatchObject({ type: "string", format: "date-time", "x-okf-duckdb-type": "TIMESTAMP WITH TIME ZONE" });
  expect(properties["valores"]?.["items"]).toMatchObject({
    type: "number",
    multipleOf: 0.0001,
    "x-okf-duckdb-type": "DECIMAL(18,4)",
  });
});

test("reuses one canonical Bundle for declared contracts and JSON Schema", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-parser-declared-bundle-ts-"));
  const conceptPath = path.join(root, "one.md");
  await writeFile(conceptPath, "---\ntype: Registro\nvalor: '12.34'\n---\n");
  const types = path.join(root, "docs", "types");
  await mkdir(types, { recursive: true });
  await writeFile(
    path.join(types, "registro.schema.sql"),
    'CREATE TABLE "Registro" (valor DECIMAL(18, 4));',
  );
  const loaded = await loadBundle(root);

  await writeFile(conceptPath, "---\ntype: ChangedAfterLoad\n---\n");

  const contracts = await compileDeclaredBundleTypeContracts(loaded, {
    specTemplate: "docs/types/{slug}.md",
  });
  expect(contracts.map((contract) => contract.conceptType)).toEqual(["Registro"]);
  const report = await exportDeclaredBundleJsonSchema(loaded, {
    specTemplate: "docs/types/{slug}.md",
  });
  expect(Object.keys(report.schemas)).toEqual(["Registro"]);
});

test("decodes file URL roots before discovering declarations", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf parser declared "));
  await writeFile(path.join(root, "one.md"), "---\ntype: Registro\n---\n");
  const types = path.join(root, "docs", "types");
  await mkdir(types, { recursive: true });
  await writeFile(
    path.join(types, "registro.schema.sql"),
    'CREATE TABLE "Registro" (valor DECIMAL(18, 4));',
  );

  const contracts = await compileDeclaredTypeContracts(pathToFileURL(root), {
    specTemplate: "docs/types/{slug}.md",
  });

  expect(contracts[0]?.root.fields.find((field) => field.name === "valor")?.value).toMatchObject({
    declaredType: { sql: "DECIMAL(18,4)", family: "decimal" },
  });
});

test("shared declared parity fixture matches Python expectations", async () => {
  const fixtureSql = fileURLToPath(
    new URL("../../tests/fixtures/declared_parity.schema.sql", import.meta.url),
  );
  const fixtureExpected = fileURLToPath(
    new URL("../../tests/fixtures/declared_parity.expected.json", import.meta.url),
  );
  const sql = await readFile(fixtureSql, "utf8");
  const expected = JSON.parse(await readFile(fixtureExpected, "utf8")) as {
    table_name: string;
    table_comment: string | null;
    column_comments: Record<string, string>;
    columns: Record<string, Record<string, unknown>>;
  };

  const schema = await parseDeclaredSchema(sql, "Parity");

  expect(schema.tableName).toBe(expected.table_name);
  expect(schema.tableComment).toBe(expected.table_comment);
  expect(schema.columnComments).toEqual(expected.column_comments);
  expect(Object.fromEntries(
    Object.entries(schema.columns).map(([name, value]) => [name, logicalPayload(value)]),
  )).toEqual(expected.columns);
});

test("requires the RFC 0006 catalog post-condition", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-parser-declared-failure-ts-"));
  await writeFile(path.join(root, "one.md"), "---\ntype: Registro\n---\n");
  const types = path.join(root, "docs", "types");
  await mkdir(types, { recursive: true });
  await writeFile(path.join(types, "registro.schema.sql"), "CREATE TABLE Wrong (id UUID);");

  await expect(
    compileDeclaredTypeContracts(root, { specTemplate: "docs/types/{slug}.md" }),
  ).rejects.toBeInstanceOf(DeclaredSchemaError);
});

test("exportDuckDb closes DuckDBInstance cleanly across consecutive exports and aligns diagnostics order", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-duckdb-instance-close-"));
  await writeFile(path.join(root, "b.md"), "not frontmatter");
  await writeFile(path.join(root, "A.md"), "not frontmatter");
  const dbDir = await mkdtemp(path.join(tmpdir(), "okf-duckdb-db-"));
  const database = path.join(dbDir, "bundle.duckdb");

  const loaded = await loadBundle(root);
  await exportDuckDb(root, { database });
  await exportDuckDb(root, { database, overwrite: true });

  const instance = await DuckDBInstance.create(database);
  try {
    const connection = await instance.connect();
    connections.push(connection);
    const reader = await connection.runAndReadAll("SELECT path FROM okf.diagnostics");
    expect(reader.getRowsJS().map((row) => row[0])).toEqual(
      loaded.diagnostics.map((item) => item.path),
    );
  } finally {
    instance.closeSync();
  }
});

test("handles case-insensitive schema/view collisions, okf.duckdb catalog names, and upfront validation", async () => {
  const { existsSync } = await import("node:fs");
  const { loadDeclaredSchemas } = await import("../src/index.js");
  const root = await bundle();
  const connection = await DuckDBConnection.create();
  connections.push(connection);

  await connection.run('CREATE SCHEMA "OKF"; CREATE VIEW "OKF"."CONCEPTS" AS SELECT 1 AS x');
  await expect(attachOkf(connection, root, { schema: "okf" })).rejects.toBeInstanceOf(
    BundleExportError,
  );
  await expect(attachOkf(connection, root, { schema: "okf", overwrite: true })).resolves.toMatchObject({
    concept_count: 2,
  });

  const dbDir = await mkdtemp(path.join(tmpdir(), "okf-duckdb-named-okf-"));
  const okfDb = path.join(dbDir, "okf.duckdb");
  await expect(exportDuckDb(root, { database: okfDb })).resolves.toMatchObject({
    database: okfDb,
    schema: "okf",
    concept_count: 2,
  });

  const badDb = path.join(dbDir, "should-not-exist.duckdb");
  await expect(exportDuckDb(root, { database: badDb, schema: "bad-schema" })).rejects.toThrow(
    "invalid DuckDB schema name",
  );
  expect(existsSync(badDb)).toBe(false);

  await expect(loadDeclaredSchemas(root, [], "no-placeholder.md")).rejects.toThrow(/must contain/u);
  const types = path.join(root, "docs", "types");
  await mkdir(types, { recursive: true });
  await writeFile(path.join(types, "node.schema.sql"), 'CREATE TABLE "Node" (id VARCHAR);');
  const schemas = await loadDeclaredSchemas(root, ["Node", "Node"], "docs/types/{slug}.md");
  expect(Object.keys(schemas)).toEqual(["Node"]);
});
