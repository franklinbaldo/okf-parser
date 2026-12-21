import { existsSync } from "node:fs";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";

import { afterEach, describe, expect, test } from "vitest";

import {
  BundleExportError,
  DeclaredSchemaError,
  NATIVE_PROTOCOL_VERSION,
  RelationalSchemaError,
  SpecTemplateError,
  SqlError,
  capabilityManifest,
  exportDuckDb,
  loadBundle,
  parseDeclaredSchema,
  parseRelationalSchema,
  sql,
  sqlResultToObjects,
} from "../src/index.js";

function resolveTestRustCore(): string {
  const configured = process.env.OKF_CORE_TEST_BIN?.trim() || process.env.OKF_CORE?.trim();
  const candidate =
    configured || path.resolve(import.meta.dirname, "../../target/release/okf-parser");
  if (!existsSync(candidate)) {
    throw new Error(
      `Rust core test binary not found at ${candidate}; set OKF_CORE_TEST_BIN or build target/release/okf-parser`,
    );
  }
  return candidate;
}

const rustCore = resolveTestRustCore();
const tempDirs: string[] = [];

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await mkdtemp(path.join(os.tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

async function createFixtureBundle(): Promise<string> {
  const root = await makeTempDir("okf-ts-duckdb-");
  await mkdir(path.join(root, "specs"), { recursive: true });
  await writeFile(path.join(root, "index.md"), "# Knowledge\n", "utf8");
  await writeFile(
    path.join(root, "alpha.md"),
    [
      "---",
      "type: Note",
      "title: Alpha",
      "amount: '12.50'",
      "due: '2026-05-01'",
      "tags:",
      "  - core",
      "  - rust",
      "---",
      "# Alpha",
      "",
      "See [Beta](beta.md).",
      "",
    ].join("\n"),
    "utf8",
  );
  await writeFile(
    path.join(root, "beta.md"),
    ["---", "type: Note", "title: Beta", "amount: '7.25'", "---", "# Beta", ""].join("\n"),
    "utf8",
  );
  await writeFile(
    path.join(root, "specs", "note.md"),
    ["---", "type: Specification", "title: Note Spec", "---", "# Note", ""].join("\n"),
    "utf8",
  );
  await writeFile(
    path.join(root, "specs", "note.schema.sql"),
    [
      "CREATE TABLE note (",
      "  amount DECIMAL(9,2),",
      "  due DATE,",
      "  tags VARCHAR[]",
      ");",
    ].join("\n"),
    "utf8",
  );
  return root;
}

afterEach(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir !== undefined) {
      await rm(dir, { recursive: true, force: true });
    }
  }
});

describe("Rust-backed DuckDB integration", () => {
  test("capabilityManifest reports duckdb as stable and protocol version 1", () => {
    expect(capabilityManifest.capabilities.duckdb).toBe("stable");
    expect(NATIVE_PROTOCOL_VERSION).toBe(1);
  });

  test("sql queries root path and preloaded Bundle, supports typed tables, limits, and errors", async () => {
    const root = await createFixtureBundle();

    const byRoot = await sql(
      root,
      "SELECT concept_id, concept_type FROM concepts WHERE concept_type = 'Note' ORDER BY concept_id",
      { rustCore },
    );
    expect(byRoot.truncated).toBe(false);
    expect(byRoot.columns.map((c) => c.name)).toEqual(["concept_id", "concept_type"]);
    expect(sqlResultToObjects(byRoot)).toEqual([
      { concept_id: "alpha", concept_type: "Note" },
      { concept_id: "beta", concept_type: "Note" },
    ]);

    const limited = await sql(root, "SELECT concept_id FROM concepts ORDER BY concept_id", {
      limit: 1,
      rustCore,
    });
    expect(limited.truncated).toBe(true);
    expect(limited.rows).toEqual([["alpha"]]);

    const bundle = await loadBundle(root, { engine: "auto", rustCore });
    const links = await sql(
      bundle,
      "SELECT source_id, raw_target, target_id, exists FROM links",
      { rustCore },
    );
    expect(sqlResultToObjects(links)).toEqual([
      { source_id: "alpha", raw_target: "beta.md", target_id: "beta", exists: true },
    ]);

    const reserved = await sql(bundle, "SELECT filename FROM reserved", { rustCore });
    expect(reserved.rows).toEqual([["index.md"]]);

    const diagnostics = await sql(bundle, "SELECT code FROM diagnostics", { rustCore });
    expect(diagnostics.rows).toEqual([]);

    const typed = await sql(
      bundle,
      "SELECT __okf_concept_id, amount, due, tags FROM okf_types.note ORDER BY __okf_concept_id",
      { specTemplate: "specs/{slug}.md", rustCore },
    );
    expect(sqlResultToObjects(typed)).toEqual([
      { __okf_concept_id: "alpha", amount: "12.50", due: "2026-05-01", tags: ["core", "rust"] },
      { __okf_concept_id: "beta", amount: "7.25", due: null, tags: null },
    ]);

    await expect(sql(bundle, "SELEC 1", { rustCore })).rejects.toBeInstanceOf(SqlError);
    await expect(
      sql(bundle, "CREATE TABLE x (id INT)", { rustCore }),
    ).rejects.toBeInstanceOf(SqlError);
    await expect(
      sql(bundle, "SELECT 1", { specTemplate: "specs/note.md", rustCore }),
    ).rejects.toBeInstanceOf(SpecTemplateError);
    await expect(sql(bundle, "SELECT 1", { limit: -1, rustCore })).rejects.toBeInstanceOf(
      RangeError,
    );
    await expect(sql(bundle, "SELECT 1", { limit: 1.5, rustCore })).rejects.toBeInstanceOf(
      RangeError,
    );
    await expect(
      sql(bundle, "SELECT 1", { exclude: ["alpha.md"], rustCore }),
    ).rejects.toBeInstanceOf(RangeError);
  });

  test("exportDuckDb writes database, reports typed tables, refuses collisions, and overwrites", async () => {
    const root = await createFixtureBundle();
    const outDir = await makeTempDir("okf-ts-duckdb-out-");
    const database = path.join(outDir, "bundle.duckdb");

    const report = await exportDuckDb(root, {
      database,
      schema: "okf",
      specTemplate: "specs/{slug}.md",
      rustCore,
    });
    expect(existsSync(database)).toBe(true);
    expect(report.schema).toBe("okf");
    expect(report.conformant).toBe(true);
    expect(report.markdown_count).toBe(4);
    expect(report.concept_count).toBe(3);
    expect(report.link_count).toBe(1);
    expect(report.diagnostic_count).toBe(0);
    expect(report.typed_schema).toBe("okf_types");
    expect(report.typed_table_count).toBe(1);
    expect(report.typed_tables).toEqual(["Note"]);
    expect(report.unrecognized_type_tables).toEqual([]);

    await expect(
      exportDuckDb(root, { database, schema: "okf", rustCore }),
    ).rejects.toMatchObject({
      name: "BundleExportError",
      schema: "okf",
    });

    try {
      await exportDuckDb(root, { database, schema: "okf", rustCore });
      throw new Error("expected BundleExportError");
    } catch (error) {
      expect(error).toBeInstanceOf(BundleExportError);
      const exportError = error as BundleExportError;
      expect(exportError.existingTables.length).toBeGreaterThan(0);
    }

    const overwritten = await exportDuckDb(root, {
      database,
      schema: "okf",
      overwrite: true,
      rustCore,
    });
    expect(overwritten.concept_count).toBe(3);
    expect(overwritten.typed_schema).toBeUndefined();
  });

  test("parseDeclaredSchema reads catalog columns, types, and comments", async () => {
    const declared = await parseDeclaredSchema(
      [
        "CREATE TABLE note (",
        "  due DATE,",
        "  amount DECIMAL(9,2),",
        "  tags VARCHAR[]",
        ");",
        "COMMENT ON TABLE note IS 'Note records';",
        "COMMENT ON COLUMN note.due IS 'Due date';",
      ].join("\n"),
      "Note",
      { rustCore },
    );
    expect(declared.table_name).toBe("note");
    expect(declared.table_comment).toBe("Note records");
    expect(declared.columns).toEqual([
      {
        name: "due",
        logical_type: { sql: "DATE", family: "date" },
        comment: "Due date",
      },
      {
        name: "amount",
        logical_type: { sql: "DECIMAL(9,2)", family: "decimal", precision: 9, scale: 2 },
      },
      {
        name: "tags",
        logical_type: {
          sql: "VARCHAR[]",
          family: "list",
          element: { sql: "VARCHAR", family: "string" },
        },
      },
    ]);

    await expect(
      parseDeclaredSchema("SELECT 1;", "Note", { rustCore }),
    ).rejects.toBeInstanceOf(DeclaredSchemaError);
    await expect(
      parseDeclaredSchema("CREATE TABLE (", "Note", { rustCore }),
    ).rejects.toBeInstanceOf(DeclaredSchemaError);
  });

  test("parseRelationalSchema reads keys and foreign keys", async () => {
    const relational = await parseRelationalSchema(
      [
        "CREATE TABLE Author (id VARCHAR PRIMARY KEY, email VARCHAR UNIQUE);",
        "CREATE TABLE Book (isbn VARCHAR PRIMARY KEY, author_id VARCHAR REFERENCES Author(id));",
      ].join("\n"),
      { rustCore },
    );
    expect(relational.keys.some((k) => k.table === "Author" && k.primary)).toBe(true);
    expect(relational.keys.some((k) => k.table === "Author" && !k.primary)).toBe(true);
    expect(relational.foreign_keys).toHaveLength(1);
    expect(relational.foreign_keys[0]).toMatchObject({
      table: "Book",
      columns: ["author_id"],
      referenced_table: "Author",
      referenced_columns: ["id"],
    });

    await expect(
      parseRelationalSchema("CREATE TABLE (", { rustCore }),
    ).rejects.toBeInstanceOf(RelationalSchemaError);
  });
});
