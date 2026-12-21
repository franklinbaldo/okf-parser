import path from "node:path";
import { fileURLToPath } from "node:url";

import type { Bundle, JsonValue } from "./core.js";
import { callRustProtocol, requireRustCore, rustLoadBundle } from "./rust-core.js";

export class SqlError extends Error {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = "SqlError";
  }
}

export class BundleExportError extends Error {
  readonly schema: string;
  readonly existingTables: readonly string[];

  constructor(
    message: string,
    schema: string,
    existingTables: readonly string[],
    options?: ErrorOptions,
  ) {
    super(message, options);
    this.name = "BundleExportError";
    this.schema = schema;
    this.existingTables = Object.freeze([...existingTables]);
  }
}

export class DeclaredSchemaError extends Error {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = "DeclaredSchemaError";
  }
}

export class RelationalSchemaError extends Error {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = "RelationalSchemaError";
  }
}

export class SpecTemplateError extends Error {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = "SpecTemplateError";
  }
}

export interface SqlColumn {
  readonly name: string;
  readonly type: string;
}

export interface SqlResult {
  readonly columns: readonly SqlColumn[];
  readonly rows: readonly (readonly JsonValue[])[];
  readonly truncated: boolean;
}

export interface SqlOptions {
  readonly exclude?: readonly string[];
  readonly specTemplate?: string;
  readonly limit?: number;
  readonly rustCore?: string;
  readonly signal?: AbortSignal;
}

export interface ExportDuckDbOptions {
  readonly database: string;
  readonly schema?: string;
  readonly overwrite?: boolean;
  readonly exclude?: readonly string[];
  readonly specTemplate?: string;
  readonly rustCore?: string;
  readonly signal?: AbortSignal;
}

export interface ExportDuckDbReport {
  readonly database: string;
  readonly schema: string;
  readonly root: string;
  readonly conformant: boolean;
  readonly markdown_count: number;
  readonly concept_count: number;
  readonly link_count: number;
  readonly diagnostic_count: number;
  readonly typed_schema?: string;
  readonly typed_table_count?: number;
  readonly typed_tables?: readonly string[];
  readonly unrecognized_type_tables?: readonly string[];
}

export type LogicalTypeFamily =
  | "string"
  | "boolean"
  | "integer"
  | "float"
  | "decimal"
  | "date"
  | "timestamp"
  | "timestamptz"
  | "uuid"
  | "list"
  | "unsupported";

export interface LogicalType {
  readonly sql: string;
  readonly family: LogicalTypeFamily;
  readonly precision?: number;
  readonly scale?: number;
  readonly element?: LogicalType;
}

export interface DeclaredColumn {
  readonly name: string;
  readonly logical_type: LogicalType;
  readonly comment?: string;
}

export interface DeclaredSchema {
  readonly table_name: string;
  readonly columns: readonly DeclaredColumn[];
  readonly table_comment?: string;
}

export interface KeyConstraint {
  readonly table: string;
  readonly columns: readonly string[];
  readonly name: string;
  readonly primary: boolean;
}

export interface ForeignKeyConstraint {
  readonly table: string;
  readonly columns: readonly string[];
  readonly referenced_table: string;
  readonly referenced_columns: readonly string[];
  readonly name: string;
}

export interface RelationalSchema {
  readonly keys: readonly KeyConstraint[];
  readonly foreign_keys: readonly ForeignKeyConstraint[];
}

const DEFAULT_READ_CONCURRENCY = 32;

const LOGICAL_TYPE_FAMILIES: ReadonlySet<string> = new Set<LogicalTypeFamily>([
  "string",
  "boolean",
  "integer",
  "float",
  "decimal",
  "date",
  "timestamp",
  "timestamptz",
  "uuid",
  "list",
  "unsupported",
]);

function expectObject(value: unknown, label: string): Readonly<Record<string, unknown>> {
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    throw new Error(`${label} must be an object`);
  }
  return value as Readonly<Record<string, unknown>>;
}

function expectArray(value: unknown, label: string): readonly unknown[] {
  if (!Array.isArray(value)) {
    throw new Error(`${label} must be an array`);
  }
  return value;
}

function expectString(value: unknown, label: string): string {
  if (typeof value !== "string") {
    throw new Error(`${label} must be a string`);
  }
  return value;
}

function expectStringArray(value: unknown, label: string): readonly string[] {
  return Object.freeze(
    expectArray(value, label).map((item, index) => expectString(item, `${label}[${index}]`)),
  );
}

function expectBoolean(value: unknown, label: string): boolean {
  if (typeof value !== "boolean") {
    throw new Error(`${label} must be a boolean`);
  }
  return value;
}

function expectNonNegativeInt(value: unknown, label: string): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) {
    throw new Error(`${label} must be a non-negative integer`);
  }
  return value;
}

function resolveRoot(rootInput: string | URL): string {
  if (rootInput instanceof URL) {
    return fileURLToPath(rootInput);
  }
  return path.resolve(rootInput);
}

function serializeBundleForWire(bundle: Bundle): Record<string, unknown> {
  return {
    root: bundle.root,
    concepts: bundle.concepts.map((concept) => ({
      concept_id: concept.conceptId,
      logical_key: concept.logicalKey,
      path: concept.path,
      concept_type: concept.conceptType,
      title: concept.title,
      description: concept.description,
      source_digest: concept.sourceDigest,
      parsed_digest: concept.parsedDigest,
      frontmatter_json: concept.frontmatterJson,
      body: concept.body,
    })),
    reserved: bundle.reserved.map((entry) => ({
      path: entry.path,
      filename: entry.filename,
      body: entry.body,
    })),
    links: bundle.links.map((link) => ({
      source_id: link.sourceId,
      raw_target: link.rawTarget,
      target_id: link.targetId,
      exists: link.exists,
      origin: link.origin,
    })),
    diagnostics: bundle.diagnostics.map((item) => ({
      code: item.code,
      severity: item.severity,
      path: item.path,
      message: item.message,
    })),
    markdown_count: bundle.markdownCount,
  };
}

function validateSqlResult(payload: Readonly<Record<string, unknown>>): SqlResult {
  const columns = Object.freeze(
    expectArray(payload.columns, "columns").map((entry, index) => {
      const item = expectObject(entry, `columns[${index}]`);
      return Object.freeze({
        name: expectString(item.name, `columns[${index}].name`),
        type: expectString(item.type, `columns[${index}].type`),
      });
    }),
  );
  const width = columns.length;
  const rows = Object.freeze(
    expectArray(payload.rows, "rows").map((entry, index) => {
      const row = expectArray(entry, `rows[${index}]`);
      if (row.length !== width) {
        throw new Error(`rows[${index}] has ${row.length} values, expected ${width}`);
      }
      return Object.freeze([...row]) as readonly JsonValue[];
    }),
  );
  const truncated = expectBoolean(payload.truncated, "truncated");
  return Object.freeze({ columns, rows, truncated });
}

function validateExportReport(payload: Readonly<Record<string, unknown>>): ExportDuckDbReport {
  const database = expectString(payload.database, "database");
  const schema = expectString(payload.schema, "schema");
  const root = expectString(payload.root, "root");
  const conformant = expectBoolean(payload.conformant, "conformant");
  const markdownCount = expectNonNegativeInt(payload.markdown_count, "markdown_count");
  const conceptCount = expectNonNegativeInt(payload.concept_count, "concept_count");
  const linkCount = expectNonNegativeInt(payload.link_count, "link_count");
  const diagnosticCount = expectNonNegativeInt(payload.diagnostic_count, "diagnostic_count");

  const hasTyped = [
    payload.typed_schema !== undefined && payload.typed_schema !== null,
    payload.typed_table_count !== undefined && payload.typed_table_count !== null,
    payload.typed_tables !== undefined && payload.typed_tables !== null,
    payload.unrecognized_type_tables !== undefined && payload.unrecognized_type_tables !== null,
  ];
  if (hasTyped.some(Boolean) && !hasTyped.every(Boolean)) {
    throw new Error("partial typed export summary in __export-duckdb response");
  }

  if (hasTyped.every(Boolean)) {
    const typedSchema = expectString(payload.typed_schema, "typed_schema");
    const typedTableCount = expectNonNegativeInt(payload.typed_table_count, "typed_table_count");
    const typedTables = expectStringArray(payload.typed_tables, "typed_tables");
    const unrecognizedTypeTables = expectStringArray(
      payload.unrecognized_type_tables,
      "unrecognized_type_tables",
    );
    if (typedTableCount !== typedTables.length) {
      throw new Error("typed_table_count does not match typed_tables length");
    }
    return Object.freeze({
      database,
      schema,
      root,
      conformant,
      markdown_count: markdownCount,
      concept_count: conceptCount,
      link_count: linkCount,
      diagnostic_count: diagnosticCount,
      typed_schema: typedSchema,
      typed_table_count: typedTableCount,
      typed_tables: typedTables,
      unrecognized_type_tables: unrecognizedTypeTables,
    });
  }

  return Object.freeze({
    database,
    schema,
    root,
    conformant,
    markdown_count: markdownCount,
    concept_count: conceptCount,
    link_count: linkCount,
    diagnostic_count: diagnosticCount,
  });
}

function validateLogicalType(value: unknown, label: string): LogicalType {
  const item = expectObject(value, label);
  const sqlText = expectString(item.sql, `${label}.sql`);
  const family = expectString(item.family, `${label}.family`);
  if (!LOGICAL_TYPE_FAMILIES.has(family)) {
    throw new Error(`${label}.family is not a valid logical type family: ${family}`);
  }
  const hasPrecision = item.precision !== undefined;
  const hasScale = item.scale !== undefined;
  if (hasPrecision !== hasScale) {
    throw new Error(`${label} must include both precision and scale or neither`);
  }
  const hasElement = item.element !== undefined;
  if (family === "list" && !hasElement) {
    throw new Error(`${label} with family "list" must include element`);
  }
  if (family !== "list" && hasElement) {
    throw new Error(`${label} with family "${family}" must not include element`);
  }
  if (hasPrecision && family !== "decimal") {
    throw new Error(`${label} with family "${family}" must not include precision/scale`);
  }
  const base: {
    sql: string;
    family: LogicalTypeFamily;
    precision?: number;
    scale?: number;
    element?: LogicalType;
  } = {
    sql: sqlText,
    family: family as LogicalTypeFamily,
  };
  if (hasPrecision && hasScale) {
    base.precision = expectNonNegativeInt(item.precision, `${label}.precision`);
    base.scale = expectNonNegativeInt(item.scale, `${label}.scale`);
  }
  if (hasElement) {
    base.element = validateLogicalType(item.element, `${label}.element`);
  }
  return Object.freeze(base);
}

function validateDeclaredSchema(payload: Readonly<Record<string, unknown>>): DeclaredSchema {
  const tableName = expectString(payload.table_name, "table_name");
  const columns = Object.freeze(
    expectArray(payload.columns, "columns").map((entry, index) => {
      const item = expectObject(entry, `columns[${index}]`);
      const base: { name: string; logical_type: LogicalType; comment?: string } = {
        name: expectString(item.name, `columns[${index}].name`),
        logical_type: validateLogicalType(item.logical_type, `columns[${index}].logical_type`),
      };
      if (item.comment !== undefined) {
        base.comment = expectString(item.comment, `columns[${index}].comment`);
      }
      return Object.freeze(base);
    }),
  );
  const result: {
    table_name: string;
    columns: readonly DeclaredColumn[];
    table_comment?: string;
  } = {
    table_name: tableName,
    columns,
  };
  if (payload.table_comment !== undefined) {
    result.table_comment = expectString(payload.table_comment, "table_comment");
  }
  return Object.freeze(result);
}

function validateRelationalSchema(payload: Readonly<Record<string, unknown>>): RelationalSchema {
  const keys = Object.freeze(
    expectArray(payload.keys, "keys").map((entry, index) => {
      const item = expectObject(entry, `keys[${index}]`);
      return Object.freeze({
        table: expectString(item.table, `keys[${index}].table`),
        columns: expectStringArray(item.columns, `keys[${index}].columns`),
        name: expectString(item.name, `keys[${index}].name`),
        primary: expectBoolean(item.primary, `keys[${index}].primary`),
      });
    }),
  );
  const foreignKeys = Object.freeze(
    expectArray(payload.foreign_keys, "foreign_keys").map((entry, index) => {
      const item = expectObject(entry, `foreign_keys[${index}]`);
      return Object.freeze({
        table: expectString(item.table, `foreign_keys[${index}].table`),
        columns: expectStringArray(item.columns, `foreign_keys[${index}].columns`),
        referenced_table: expectString(
          item.referenced_table,
          `foreign_keys[${index}].referenced_table`,
        ),
        referenced_columns: expectStringArray(
          item.referenced_columns,
          `foreign_keys[${index}].referenced_columns`,
        ),
        name: expectString(item.name, `foreign_keys[${index}].name`),
      });
    }),
  );
  return Object.freeze({ keys, foreign_keys: foreignKeys });
}

export async function sql(
  bundleOrRoot: Bundle | string | URL,
  query: string,
  options: SqlOptions = {},
): Promise<SqlResult> {
  if (
    options.limit !== undefined &&
    (typeof options.limit !== "number" ||
      !Number.isSafeInteger(options.limit) ||
      options.limit < 0)
  ) {
    throw new RangeError("limit must be a non-negative integer");
  }
  let bundle: Bundle;
  if (typeof bundleOrRoot === "string" || bundleOrRoot instanceof URL) {
    const resolvedRoot = resolveRoot(bundleOrRoot);
    const executable = requireRustCore(
      options.rustCore === undefined ? {} : { explicit: options.rustCore },
    );
    bundle = await rustLoadBundle(resolvedRoot, executable, {
      readConcurrency: DEFAULT_READ_CONCURRENCY,
      ...(options.exclude === undefined ? {} : { exclude: options.exclude }),
      ...(options.signal === undefined ? {} : { signal: options.signal }),
    });
  } else {
    if (options.exclude !== undefined && options.exclude.length > 0) {
      throw new RangeError("exclude cannot be passed when querying an already-loaded Bundle");
    }
    bundle = bundleOrRoot;
  }

  const result = await callRustProtocol(
    "__sql",
    {
      bundle: serializeBundleForWire(bundle),
      query,
      spec_template: options.specTemplate ?? null,
      limit: options.limit ?? null,
    },
    {
      ...(options.rustCore === undefined ? {} : { rustCore: options.rustCore }),
      ...(options.signal === undefined ? {} : { signal: options.signal }),
      errors: {
        query: (message) => new SqlError(message),
        spec_template: (message) => new SpecTemplateError(message),
        declared_schema: (message) => new DeclaredSchemaError(message),
      },
    },
  );
  return validateSqlResult(result);
}

export function sqlResultToObjects(
  result: SqlResult,
): readonly Readonly<Record<string, JsonValue>>[] {
  const names = result.columns.map((column) => column.name);
  return Object.freeze(
    result.rows.map((row) => {
      const record: Record<string, JsonValue> = {};
      for (let index = 0; index < names.length; index += 1) {
        const name = names[index];
        if (name !== undefined) {
          record[name] = row[index] ?? null;
        }
      }
      return Object.freeze(record);
    }),
  );
}

export async function exportDuckDb(
  rootInput: string | URL,
  options: ExportDuckDbOptions,
): Promise<ExportDuckDbReport> {
  const resolvedRoot = resolveRoot(rootInput);
  const result = await callRustProtocol(
    "__export-duckdb",
    {
      path: resolvedRoot,
      database: options.database,
      schema: options.schema ?? "okf",
      overwrite: options.overwrite ?? false,
      exclude: [...(options.exclude ?? [])],
      spec_template: options.specTemplate ?? null,
    },
    {
      ...(options.rustCore === undefined ? {} : { rustCore: options.rustCore }),
      ...(options.signal === undefined ? {} : { signal: options.signal }),
      errors: {
        spec_template: (message) => new SpecTemplateError(message),
        declared_schema: (message) => new DeclaredSchemaError(message),
      },
    },
  );

  if ("error" in result) {
    const message = expectString(result.error, "error");
    const schema = expectString(result.schema, "schema");
    const existingTables = expectStringArray(result.existing_tables, "existing_tables");
    if (existingTables.length === 0) {
      throw new Error("__export-duckdb refusal must name at least one existing table");
    }
    throw new BundleExportError(message, schema, existingTables);
  }

  return validateExportReport(result);
}

export async function parseDeclaredSchema(
  sqlText: string,
  conceptType: string,
  options: { readonly rustCore?: string; readonly signal?: AbortSignal } = {},
): Promise<DeclaredSchema> {
  const result = await callRustProtocol(
    "__declared-schema",
    { sql: sqlText, concept_type: conceptType },
    {
      ...(options.rustCore === undefined ? {} : { rustCore: options.rustCore }),
      ...(options.signal === undefined ? {} : { signal: options.signal }),
      errors: {
        declared_schema: (message) => new DeclaredSchemaError(message),
      },
    },
  );
  return validateDeclaredSchema(result);
}

export async function parseRelationalSchema(
  sqlText: string,
  options: { readonly rustCore?: string; readonly signal?: AbortSignal } = {},
): Promise<RelationalSchema> {
  const result = await callRustProtocol(
    "__relational-schema",
    { sql: sqlText },
    {
      ...(options.rustCore === undefined ? {} : { rustCore: options.rustCore }),
      ...(options.signal === undefined ? {} : { signal: options.signal }),
      errors: {
        relational_schema: (message) => new RelationalSchemaError(message),
      },
    },
  );
  return validateRelationalSchema(result);
}
