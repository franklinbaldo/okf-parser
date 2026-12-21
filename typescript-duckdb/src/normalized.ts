import path from "node:path";

import {
  type DuckDBAppender,
  DuckDBConnection,
  DuckDBInstance,
} from "@duckdb/node-api";
import {
  type Bundle,
  type Diagnostic,
  type LoadOptions,
  compareDiagnostics,
  loadBundle,
} from "@franklinbaldo/okf-parser";

const IDENTIFIER_RE = /^[A-Za-z_][A-Za-z0-9_]*$/u;
const TABLE_NAMES = ["concepts", "links", "reserved", "diagnostics"] as const;

type TableName = (typeof TABLE_NAMES)[number];

export interface AttachOptions extends LoadOptions {
  readonly schema?: string;
  readonly overwrite?: boolean;
}

export interface ExportOptions extends AttachOptions {
  readonly database: string;
}

export interface ExportReport {
  readonly schema: string;
  readonly root: string;
  readonly conformant: boolean;
  readonly markdown_count: number;
  readonly concept_count: number;
  readonly link_count: number;
  readonly diagnostic_count: number;
}

export interface FileExportReport extends ExportReport {
  readonly database: string;
}

export class BundleExportError extends Error {
  readonly schemaName: string;
  readonly tables: readonly TableName[];

  constructor(schemaName: string, tables: readonly TableName[]) {
    super(
      `schema ${JSON.stringify(schemaName)} already contains ${tables.join(", ")}; ` +
        "pass overwrite: true or choose another database or schema",
    );
    this.name = "BundleExportError";
    this.schemaName = schemaName;
    this.tables = Object.freeze([...tables]);
  }
}

export function duckDbIdentifierKey(identifier: string): string {
  return [...identifier]
    .map((character) =>
      character >= "A" && character <= "Z" ? character.toLowerCase() : character,
    )
    .join("");
}

export function validateSchemaName(schema: string): void {
  if (!IDENTIFIER_RE.test(schema)) {
    throw new TypeError(`invalid DuckDB schema name: ${JSON.stringify(schema)}`);
  }
}

export function quotedIdentifier(value: string): string {
  return `"${value.replaceAll('"', '""')}"`;
}

export async function withInstance<T>(
  database: string,
  fn: (instance: DuckDBInstance) => Promise<T>,
): Promise<T> {
  const instance = await DuckDBInstance.create(database);
  let failed = false;
  try {
    return await fn(instance);
  } catch (error) {
    failed = true;
    try {
      instance.closeSync();
    } catch {
      // Preserve the primary error instead of masking it with a close failure.
    }
    throw error;
  } finally {
    if (!failed) {
      instance.closeSync();
    }
  }
}

export async function withConnection<T>(
  fn: (connection: DuckDBConnection) => Promise<T>,
  instance?: DuckDBInstance,
): Promise<T> {
  const connection =
    instance === undefined ? await DuckDBConnection.create() : await instance.connect();
  let failed = false;
  try {
    return await fn(connection);
  } catch (error) {
    failed = true;
    try {
      connection.closeSync();
    } catch {
      // Preserve the primary error instead of masking it with a close failure.
    }
    throw error;
  } finally {
    if (!failed) {
      connection.closeSync();
    }
  }
}

export async function withTransaction<T>(
  connection: DuckDBConnection,
  fn: () => Promise<T>,
): Promise<T> {
  await connection.run("BEGIN TRANSACTION");
  let committed = false;
  try {
    const result = await fn();
    await connection.run("COMMIT");
    committed = true;
    return result;
  } catch (error) {
    if (!committed) {
      try {
        await connection.run("ROLLBACK");
      } catch {
        // Preserve the primary error instead of masking it with a ROLLBACK failure.
      }
    }
    throw error;
  }
}

export async function withAppender<T>(
  connection: DuckDBConnection,
  table: string,
  schema: string,
  fn: (appender: DuckDBAppender) => T | Promise<T>,
  catalog?: string,
): Promise<T> {
  const appender = await connection.createAppender(table, schema, catalog);
  let failed = false;
  try {
    return await fn(appender);
  } catch (error) {
    failed = true;
    try {
      appender.closeSync();
    } catch {
      // Preserve the primary error instead of masking it with an appender close failure.
    }
    throw error;
  } finally {
    if (!failed) {
      appender.closeSync();
    }
  }
}

export type SchemaRelationKind = "table" | "view";

export interface SchemaRelation {
  readonly name: string;
  readonly kind: SchemaRelationKind;
}

export async function currentDatabase(connection: DuckDBConnection): Promise<string> {
  const reader = await connection.runAndReadAll("SELECT current_database()");
  const value = reader.getRowsJS()[0]?.[0];
  if (typeof value !== "string" || value === "") {
    throw new TypeError("DuckDB returned an invalid current_database() name");
  }
  return value;
}

export function qualifiedSchema(catalog: string, schema: string): string {
  return `${quotedIdentifier(catalog)}.${quotedIdentifier(schema)}`;
}

export function qualifiedTable(catalog: string, schema: string, table: string): string {
  return `${quotedIdentifier(catalog)}.${quotedIdentifier(schema)}.${quotedIdentifier(table)}`;
}

export async function listSchemaRelations(
  connection: DuckDBConnection,
  catalog: string,
  schema: string,
): Promise<readonly SchemaRelation[]> {
  const reader = await connection.runAndReadAll(
    "SELECT table_schema, table_name, table_type FROM information_schema.tables " +
      "WHERE table_catalog = $catalog ORDER BY table_name",
    { catalog },
  );
  const targetSchema = duckDbIdentifierKey(schema);
  const relations: SchemaRelation[] = [];
  for (const row of reader.getRowsJS()) {
    const [rowSchema, rowName, rowType] = row;
    if (typeof rowSchema !== "string" || typeof rowName !== "string" || typeof rowType !== "string") {
      throw new TypeError("DuckDB catalog returned malformed relation metadata");
    }
    if (duckDbIdentifierKey(rowSchema) !== targetSchema) continue;
    relations.push(
      Object.freeze({
        name: rowName,
        kind: rowType.toUpperCase().includes("VIEW") ? "view" : "table",
      }),
    );
  }
  return Object.freeze(relations);
}

export async function dropRelation(
  connection: DuckDBConnection,
  catalog: string,
  schema: string,
  relation: SchemaRelation,
): Promise<void> {
  const keyword = relation.kind === "view" ? "VIEW" : "TABLE";
  await connection.run(`DROP ${keyword} IF EXISTS ${qualifiedTable(catalog, schema, relation.name)}`);
}

async function existingTables(
  connection: DuckDBConnection,
  catalog: string,
  schema: string,
): Promise<readonly { readonly logical: TableName; readonly relation: SchemaRelation }[]> {
  const present = await listSchemaRelations(connection, catalog, schema);
  const matched: Array<{ readonly logical: TableName; readonly relation: SchemaRelation }> = [];
  for (const logical of TABLE_NAMES) {
    const wanted = duckDbIdentifierKey(logical);
    for (const relation of present) {
      if (duckDbIdentifierKey(relation.name) === wanted) {
        matched.push({ logical, relation });
      }
    }
  }
  return matched;
}

function appendNullableVarchar(appender: DuckDBAppender, value: string | null): void {
  if (value === null) appender.appendNull();
  else appender.appendVarchar(value);
}

async function replaceConcepts(
  connection: DuckDBConnection,
  catalog: string,
  schema: string,
  bundle: Bundle,
): Promise<void> {
  const table = qualifiedTable(catalog, schema, "concepts");
  await connection.run(`DROP TABLE IF EXISTS ${table}`);
  await connection.run(
    `CREATE TABLE ${table} (` +
      "concept_id VARCHAR NOT NULL, logical_key VARCHAR NOT NULL, path VARCHAR NOT NULL, " +
      "concept_type VARCHAR NOT NULL, title VARCHAR, description VARCHAR, " +
      "source_digest VARCHAR NOT NULL, parsed_digest VARCHAR NOT NULL, " +
      "frontmatter_json VARCHAR NOT NULL, body VARCHAR NOT NULL)",
  );
  await withAppender(
    connection,
    "concepts",
    schema,
    (appender) => {
      for (const row of bundle.concepts) {
        appender.appendVarchar(row.conceptId);
        appender.appendVarchar(row.logicalKey);
        appender.appendVarchar(row.path);
        appender.appendVarchar(row.conceptType);
        appendNullableVarchar(appender, row.title);
        appendNullableVarchar(appender, row.description);
        appender.appendVarchar(row.sourceDigest);
        appender.appendVarchar(row.parsedDigest);
        appender.appendVarchar(row.frontmatterJson);
        appender.appendVarchar(row.body);
        appender.endRow();
      }
    },
    catalog,
  );
}

async function replaceLinks(
  connection: DuckDBConnection,
  catalog: string,
  schema: string,
  bundle: Bundle,
): Promise<void> {
  const table = qualifiedTable(catalog, schema, "links");
  await connection.run(`DROP TABLE IF EXISTS ${table}`);
  await connection.run(
    `CREATE TABLE ${table} (` +
      "source_id VARCHAR NOT NULL, raw_target VARCHAR NOT NULL, target_id VARCHAR, " +
      "exists BOOLEAN NOT NULL, origin VARCHAR NOT NULL)",
  );
  await withAppender(
    connection,
    "links",
    schema,
    (appender) => {
      for (const row of bundle.links) {
        appender.appendVarchar(row.sourceId);
        appender.appendVarchar(row.rawTarget);
        appendNullableVarchar(appender, row.targetId);
        appender.appendBoolean(row.exists);
        appender.appendVarchar(row.origin);
        appender.endRow();
      }
    },
    catalog,
  );
}

async function replaceReserved(
  connection: DuckDBConnection,
  catalog: string,
  schema: string,
  bundle: Bundle,
): Promise<void> {
  const table = qualifiedTable(catalog, schema, "reserved");
  await connection.run(`DROP TABLE IF EXISTS ${table}`);
  await connection.run(
    `CREATE TABLE ${table} (` +
      "path VARCHAR NOT NULL, filename VARCHAR NOT NULL, body VARCHAR NOT NULL)",
  );
  await withAppender(
    connection,
    "reserved",
    schema,
    (appender) => {
      for (const row of bundle.reserved) {
        appender.appendVarchar(row.path);
        appender.appendVarchar(row.filename);
        appender.appendVarchar(row.body);
        appender.endRow();
      }
    },
    catalog,
  );
}

function orderedDiagnostics(diagnostics: readonly Diagnostic[]): readonly Diagnostic[] {
  return [...diagnostics].sort(compareDiagnostics);
}

async function replaceDiagnostics(
  connection: DuckDBConnection,
  catalog: string,
  schema: string,
  bundle: Bundle,
): Promise<void> {
  const table = qualifiedTable(catalog, schema, "diagnostics");
  await connection.run(`DROP TABLE IF EXISTS ${table}`);
  await connection.run(
    `CREATE TABLE ${table} (` +
      "code VARCHAR NOT NULL, severity VARCHAR NOT NULL, path VARCHAR NOT NULL, " +
      "message VARCHAR NOT NULL)",
  );
  await withAppender(
    connection,
    "diagnostics",
    schema,
    (appender) => {
      for (const row of orderedDiagnostics(bundle.diagnostics)) {
        appender.appendVarchar(row.code);
        appender.appendVarchar(row.severity);
        appender.appendVarchar(row.path);
        appender.appendVarchar(row.message);
        appender.endRow();
      }
    },
    catalog,
  );
}

export async function attachBundle(
  connection: DuckDBConnection,
  bundle: Bundle,
  options: AttachOptions = {},
): Promise<ExportReport> {
  const schema = options.schema ?? "okf";
  validateSchemaName(schema);
  const catalog = await currentDatabase(connection);

  await withTransaction(connection, async () => {
    const collisions = await existingTables(connection, catalog, schema);
    if (collisions.length > 0 && options.overwrite !== true) {
      const uniqueNames = [...new Set(collisions.map((item) => item.logical))];
      throw new BundleExportError(schema, uniqueNames);
    }
    await connection.run(`CREATE SCHEMA IF NOT EXISTS ${qualifiedSchema(catalog, schema)}`);
    for (const collision of collisions) {
      await dropRelation(connection, catalog, schema, collision.relation);
    }
    await replaceConcepts(connection, catalog, schema, bundle);
    await replaceLinks(connection, catalog, schema, bundle);
    await replaceReserved(connection, catalog, schema, bundle);
    await replaceDiagnostics(connection, catalog, schema, bundle);
  });

  return {
    schema,
    root: bundle.root,
    conformant: !bundle.diagnostics.some((item) => item.severity === "error"),
    markdown_count: bundle.markdownCount,
    concept_count: bundle.concepts.length,
    link_count: bundle.links.length,
    diagnostic_count: bundle.diagnostics.length,
  };
}

export async function attachOkf(
  connection: DuckDBConnection,
  root: string | URL,
  options: AttachOptions = {},
): Promise<ExportReport> {
  const schema = options.schema ?? "okf";
  validateSchemaName(schema);
  const bundle = await loadBundle(root, {
    ...(options.exclude === undefined ? {} : { exclude: options.exclude }),
    ...(options.readConcurrency === undefined ? {} : { readConcurrency: options.readConcurrency }),
    ...(options.signal === undefined ? {} : { signal: options.signal }),
    ...(options.rustCore === undefined ? {} : { rustCore: options.rustCore }),
  });
  return attachBundle(connection, bundle, options);
}

export async function exportDuckDb(
  root: string | URL,
  options: ExportOptions,
): Promise<FileExportReport> {
  if (options.database.trim() === "") {
    throw new TypeError("database path must not be blank");
  }
  const schema = options.schema ?? "okf";
  validateSchemaName(schema);
  const bundle = await loadBundle(root, {
    ...(options.exclude === undefined ? {} : { exclude: options.exclude }),
    ...(options.readConcurrency === undefined ? {} : { readConcurrency: options.readConcurrency }),
    ...(options.signal === undefined ? {} : { signal: options.signal }),
    ...(options.rustCore === undefined ? {} : { rustCore: options.rustCore }),
  });
  const database = path.resolve(options.database);
  return withInstance(database, (instance) =>
    withConnection(async (connection) => {
      const report = await attachBundle(connection, bundle, options);
      return { ...report, database };
    }, instance),
  );
}
