import {
  type DuckDBConnection,
  type DuckDBValue,
  listValue,
} from "@duckdb/node-api";
import type {
  Bundle,
  DeclaredLogicalType,
  FrontmatterValue,
} from "@franklinbaldo/okf-parser";

import type { DeclaredCatalogSchema } from "./declared.js";
import {
  type SchemaRelation,
  currentDatabase,
  dropRelation,
  duckDbIdentifierKey,
  listSchemaRelations,
  qualifiedSchema,
  qualifiedTable,
  quotedIdentifier,
  validateSchemaName,
  withTransaction,
} from "./normalized.js";

export { duckDbIdentifierKey };

const INTERNAL_COLUMNS = [
  "__okf_path",
  "__okf_concept_id",
  "__okf_logical_key",
  "__okf_body",
  "__okf_body_lines",
] as const;
const OKF_PREFIX = "__okf_";

export interface TypedMaterializeOptions {
  readonly schema?: string;
  readonly overwrite?: boolean;
}

export interface TypedMaterialization {
  readonly schema: string;
  readonly tables: readonly string[];
  readonly unrecognized_tables: readonly string[];
}

type TypedFieldPlan =
  | {
      readonly kind: "declared";
      readonly name: string;
      readonly declaredType: DeclaredLogicalType;
      readonly rawName: string;
      readonly comment?: string;
    }
  | {
      readonly kind: "undeclared";
      readonly name: string;
    };

interface TypedTablePlan {
  readonly conceptType: string;
  readonly fields: readonly TypedFieldPlan[];
  readonly tableComment: string | null;
}

interface ConceptRow {
  readonly path: string;
  readonly conceptId: string;
  readonly logicalKey: string;
  readonly body: string;
  readonly frontmatter: Readonly<Record<string, FrontmatterValue>>;
}

interface ExistingComments {
  readonly table: string | null;
  readonly columns: Readonly<Record<string, string>>;
}

export class TypedTableError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "TypedTableError";
  }
}

export class TypedTableCollisionError extends TypedTableError {
  readonly schemaName: string;
  readonly tables: readonly string[];

  constructor(schemaName: string, tables: readonly string[]) {
    super(`schema ${JSON.stringify(schemaName)} already contains ${tables.join(", ")}`);
    this.name = "TypedTableCollisionError";
    this.schemaName = schemaName;
    this.tables = Object.freeze([...tables]);
  }
}

function assertNever(value: never): never {
  throw new TypeError(`unexpected discriminated union member: ${JSON.stringify(value)}`);
}

function isReserved(name: string): boolean {
  return name.slice(0, OKF_PREFIX.length).toLowerCase() === OKF_PREFIX;
}

function quoteLiteral(value: string): string {
  return `'${value.replaceAll("'", "''")}'`;
}

function parseFrontmatter(value: string): Readonly<Record<string, FrontmatterValue>> {
  const parsed: unknown = JSON.parse(value);
  if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new TypedTableError("serialized frontmatter is not an object");
  }
  return parsed as Readonly<Record<string, FrontmatterValue>>;
}

function rowsByType(bundle: Bundle): Map<string, ConceptRow[]> {
  const result = new Map<string, ConceptRow[]>();
  for (const concept of bundle.concepts) {
    const rows = result.get(concept.conceptType) ?? [];
    rows.push({
      path: concept.path,
      conceptId: concept.conceptId,
      logicalKey: concept.logicalKey,
      body: concept.body,
      frontmatter: parseFrontmatter(concept.frontmatterJson),
    });
    result.set(concept.conceptType, rows);
  }
  return result;
}

function declaredAliases(
  frontmatter: Readonly<Record<string, FrontmatterValue>>,
  declared: Readonly<Record<string, DeclaredLogicalType>>,
): Readonly<Record<string, string>> {
  const byKey = new Map(Object.keys(declared).map((name) => [duckDbIdentifierKey(name), name]));
  const aliases: Record<string, string> = {};
  for (const authored of Object.keys(frontmatter)) {
    const canonical = byKey.get(duckDbIdentifierKey(authored));
    if (canonical === undefined) continue;
    const previous = aliases[canonical];
    if (previous !== undefined && previous !== authored) {
      throw new TypedTableError(
        `frontmatter contains fields ${JSON.stringify(previous)} and ${JSON.stringify(authored)} ` +
        `that collide with declared column ${JSON.stringify(canonical)} under DuckDB identifier equality`,
      );
    }
    aliases[canonical] = authored;
  }
  return aliases;
}

function buildPlan(
  conceptType: string,
  rows: readonly ConceptRow[],
  declaration: DeclaredCatalogSchema,
): TypedTablePlan {
  const declared = Object.fromEntries(
    Object.entries(declaration.columns).filter(([name]) => !isReserved(name)),
  );
  const declaredKeys = new Set(Object.keys(declared).map(duckDbIdentifierKey));
  const spellings = new Map<string, Set<string>>();
  const structured = new Set<string>();
  for (const row of rows) {
    declaredAliases(row.frontmatter, declared);
    for (const [name, value] of Object.entries(row.frontmatter)) {
      const key = duckDbIdentifierKey(name);
      if (declaredKeys.has(key) || isReserved(name)) continue;
      const names = spellings.get(key) ?? new Set<string>();
      names.add(name);
      spellings.set(key, names);
      if (!(typeof value === "string" || value === null)) structured.add(key);
    }
  }

  const fields: TypedFieldPlan[] = Object.entries(declared).map(([name, declaredType]) => ({
    kind: "declared" as const,
    name,
    declaredType,
    rawName: `__okf_raw_${name}`,
    ...(declaration.columnComments[name] === undefined
      ? {}
      : { comment: declaration.columnComments[name] }),
  }));
  for (const [key, names] of [...spellings].sort(([left], [right]) => left.localeCompare(right, "en"))) {
    if (structured.has(key)) continue;
    if (names.size !== 1) {
      throw new TypedTableError(
        `type ${JSON.stringify(conceptType)} has undeclared fields that collide under DuckDB identifier equality: ` +
        [...names].sort().map((name) => JSON.stringify(name)).join(", "),
      );
    }
    const [name] = [...names];
    if (name !== undefined) fields.push({ kind: "undeclared", name });
  }
  return {
    conceptType,
    fields: Object.freeze(fields),
    tableComment: declaration.tableComment,
  };
}

type RawCarrier = "scalar_text" | "flat_list_text" | "structured_json";

function rawCarrier(logicalType: DeclaredLogicalType): RawCarrier {
  if (logicalType.family === "list") {
    const elementFamily = logicalType.element.family;
    return elementFamily !== "list" && elementFamily !== "other"
      ? "flat_list_text"
      : "structured_json";
  }
  if (logicalType.family === "other") {
    const upper = logicalType.sql.toUpperCase();
    if (
      upper === "JSON" ||
      upper.startsWith("STRUCT(") ||
      upper.startsWith("MAP(") ||
      upper.startsWith("UNION(") ||
      upper.endsWith("]")
    ) {
      return "structured_json";
    }
  }
  return "scalar_text";
}

function rawSqlType(logicalType: DeclaredLogicalType): string {
  return rawCarrier(logicalType) === "flat_list_text" ? "VARCHAR[]" : "VARCHAR";
}

function ddl(plan: TypedTablePlan, catalog: string, schema: string): string {
  const columns = [
    '"__okf_path" VARCHAR',
    '"__okf_concept_id" VARCHAR',
    '"__okf_logical_key" VARCHAR',
    '"__okf_body" VARCHAR',
    '"__okf_body_lines" VARCHAR[]',
  ];
  for (const field of plan.fields) {
    switch (field.kind) {
      case "declared":
        columns.push(`${quotedIdentifier(field.rawName)} ${rawSqlType(field.declaredType)}`);
        columns.push(`${quotedIdentifier(field.name)} ${field.declaredType.sql}`);
        break;
      case "undeclared":
        columns.push(`${quotedIdentifier(field.name)} VARCHAR`);
        break;
      default:
        return assertNever(field);
    }
  }
  return `CREATE TABLE ${qualifiedTable(catalog, schema, plan.conceptType)} (${columns.join(", ")})`;
}

function splitLines(body: string): readonly string[] {
  if (body === "") return [];
  const normalized = body.replaceAll("\r\n", "\n").replaceAll("\r", "\n");
  const lines = normalized.split("\n");
  if (lines.at(-1) === "") lines.pop();
  return lines;
}

function rawDeclaredValue(
  value: FrontmatterValue | undefined,
  logicalType: DeclaredLogicalType,
): DuckDBValue {
  if (value === undefined || value === null) return null;
  const carrier = rawCarrier(logicalType);
  switch (carrier) {
    case "flat_list_text":
      if (Array.isArray(value) && value.every((item) => typeof item === "string" || item === null)) {
        return listValue(value);
      }
      return null;
    case "structured_json":
      return JSON.stringify(value);
    case "scalar_text":
      return typeof value === "string" ? value : null;
    default:
      return assertNever(carrier);
  }
}

function rowValues(row: ConceptRow, plan: TypedTablePlan): readonly DuckDBValue[] {
  const declared = Object.fromEntries(
    plan.fields
      .filter((field): field is Extract<TypedFieldPlan, { readonly kind: "declared" }> =>
        field.kind === "declared",
      )
      .map((field) => [field.name, field.declaredType]),
  );
  const aliases = declaredAliases(row.frontmatter, declared);
  const values: DuckDBValue[] = [
    row.path,
    row.conceptId,
    row.logicalKey,
    row.body,
    listValue([...splitLines(row.body)]),
  ];
  for (const field of plan.fields) {
    switch (field.kind) {
      case "declared": {
        const authored = aliases[field.name];
        values.push(
          rawDeclaredValue(authored === undefined ? undefined : row.frontmatter[authored], field.declaredType),
        );
        break;
      }
      case "undeclared": {
        const value = row.frontmatter[field.name];
        values.push(typeof value === "string" || value === null ? value : null);
        break;
      }
      default:
        return assertNever(field);
    }
  }
  return values;
}

function insertColumns(plan: TypedTablePlan): readonly string[] {
  return [
    ...INTERNAL_COLUMNS,
    ...plan.fields.map((field) => {
      switch (field.kind) {
        case "declared":
          return field.rawName;
        case "undeclared":
          return field.name;
        default:
          return assertNever(field);
      }
    }),
  ];
}

async function insertRows(
  connection: DuckDBConnection,
  catalog: string,
  schema: string,
  plan: TypedTablePlan,
  rows: readonly ConceptRow[],
): Promise<void> {
  if (rows.length === 0) return;
  const columns = insertColumns(plan);
  const placeholders = columns.map((_, index) => `$${index + 1}`).join(", ");
  const sql = `INSERT INTO ${qualifiedTable(catalog, schema, plan.conceptType)} (` +
    `${columns.map(quotedIdentifier).join(", ")}) VALUES (${placeholders})`;
  for (const row of rows) await connection.run(sql, [...rowValues(row, plan)]);
}

async function populateTyped(
  connection: DuckDBConnection,
  catalog: string,
  schema: string,
  plan: TypedTablePlan,
): Promise<void> {
  const assignments = plan.fields.flatMap((field) => {
    switch (field.kind) {
      case "declared":
        return [
          `${quotedIdentifier(field.name)} = TRY_CAST(${quotedIdentifier(field.rawName)} AS ${field.declaredType.sql})`,
        ];
      case "undeclared":
        return [];
      default:
        return assertNever(field);
    }
  });
  if (assignments.length === 0) return;
  await connection.run(
    `UPDATE ${qualifiedTable(catalog, schema, plan.conceptType)} SET ${assignments.join(", ")}`,
  );
}

async function existingComments(
  connection: DuckDBConnection,
  catalog: string,
  schema: string,
  table: string,
): Promise<ExistingComments> {
  const schemaKey = duckDbIdentifierKey(schema);
  const tableKey = duckDbIdentifierKey(table);
  const tableReader = await connection.runAndReadAll(
    "SELECT schema_name, table_name, comment FROM duckdb_tables() WHERE database_name = $catalog",
    { catalog },
  );
  let tableComment: string | null = null;
  for (const row of tableReader.getRowsJS()) {
    const [rowSchema, rowTable, rowComment] = row;
    if (typeof rowSchema !== "string" || typeof rowTable !== "string") {
      throw new TypedTableError("DuckDB catalog returned malformed table comment metadata");
    }
    if (duckDbIdentifierKey(rowSchema) !== schemaKey || duckDbIdentifierKey(rowTable) !== tableKey) {
      continue;
    }
    if (rowComment !== null && typeof rowComment !== "string") {
      throw new TypedTableError("DuckDB catalog returned a non-string table comment");
    }
    tableComment = rowComment;
    break;
  }

  const columnReader = await connection.runAndReadAll(
    "SELECT schema_name, table_name, column_name, comment FROM duckdb_columns() " +
      "WHERE database_name = $catalog AND comment IS NOT NULL",
    { catalog },
  );
  const columns: Record<string, string> = {};
  for (const row of columnReader.getRowsJS()) {
    const [rowSchema, rowTable, rowColumn, rowComment] = row;
    if (
      typeof rowSchema !== "string" ||
      typeof rowTable !== "string" ||
      typeof rowColumn !== "string" ||
      typeof rowComment !== "string"
    ) {
      throw new TypedTableError("DuckDB catalog returned malformed column comment metadata");
    }
    if (duckDbIdentifierKey(rowSchema) !== schemaKey || duckDbIdentifierKey(rowTable) !== tableKey) {
      continue;
    }
    columns[duckDbIdentifierKey(rowColumn)] = rowComment;
  }
  return { table: tableComment, columns };
}

async function applyComments(
  connection: DuckDBConnection,
  catalog: string,
  schema: string,
  plan: TypedTablePlan,
  prior: ExistingComments,
): Promise<void> {
  const tableComment = plan.tableComment ?? prior.table;
  const targetTable = qualifiedTable(catalog, schema, plan.conceptType);
  if (tableComment !== null) {
    await connection.run(`COMMENT ON TABLE ${targetTable} IS ${quoteLiteral(tableComment)}`);
  }
  for (const field of plan.fields) {
    let comment: string | undefined;
    const columnKey = duckDbIdentifierKey(field.name);
    switch (field.kind) {
      case "declared":
        comment = field.comment ?? prior.columns[columnKey];
        break;
      case "undeclared":
        comment = prior.columns[columnKey];
        break;
      default:
        return assertNever(field);
    }
    if (comment === undefined) continue;
    await connection.run(
      `COMMENT ON COLUMN ${targetTable}.${quotedIdentifier(field.name)} IS ${quoteLiteral(comment)}`,
    );
  }
}

function matchingExisting(existing: readonly SchemaRelation[], name: string): SchemaRelation | undefined {
  const key = duckDbIdentifierKey(name);
  const matches = existing.filter((item) => duckDbIdentifierKey(item.name) === key);
  if (matches.length > 1) {
    throw new TypedTableError(`schema contains more than one table resolving as ${JSON.stringify(name)}`);
  }
  return matches[0];
}

async function withUtcTimeZone<T>(
  connection: DuckDBConnection,
  fn: () => Promise<T>,
): Promise<T> {
  const tzReader = await connection.runAndReadAll("SELECT current_setting('TimeZone')");
  const previousTimeZone = tzReader.getRowsJS()[0]?.[0];
  if (typeof previousTimeZone !== "string" || previousTimeZone === "") {
    throw new TypedTableError("DuckDB returned an invalid TimeZone setting");
  }
  await connection.run("SET TimeZone = 'UTC'");
  let failed = false;
  try {
    return await fn();
  } catch (error) {
    failed = true;
    if (previousTimeZone !== "UTC") {
      try {
        await connection.run(`SET TimeZone = ${quoteLiteral(previousTimeZone)}`);
      } catch {
        // Preserve primary error instead of masking with TimeZone restoration failure.
      }
    }
    throw error;
  } finally {
    if (!failed && previousTimeZone !== "UTC") {
      await connection.run(`SET TimeZone = ${quoteLiteral(previousTimeZone)}`);
    }
  }
}

export async function materializeTypedBundle(
  connection: DuckDBConnection,
  bundle: Bundle,
  declarations: Readonly<Record<string, DeclaredCatalogSchema>>,
  options: TypedMaterializeOptions = {},
): Promise<TypedMaterialization> {
  const schema = options.schema ?? "okf_types";
  validateSchemaName(schema);
  const catalog = await currentDatabase(connection);
  const rows = rowsByType(bundle);
  const plans = Object.entries(declarations)
    .sort(([left], [right]) => left.localeCompare(right, "en"))
    .map(([conceptType, declaration]) => buildPlan(conceptType, rows.get(conceptType) ?? [], declaration));
  const plannedKeys = new Map<string, string>();
  for (const plan of plans) {
    const key = duckDbIdentifierKey(plan.conceptType);
    const previous = plannedKeys.get(key);
    if (previous !== undefined && previous !== plan.conceptType) {
      throw new TypedTableError(
        `concept types ${JSON.stringify(previous)} and ${JSON.stringify(plan.conceptType)} collide under DuckDB identifier equality`,
      );
    }
    plannedKeys.set(key, plan.conceptType);
  }

  if (plans.length === 0) {
    const existing = await withTransaction(connection, () =>
      listSchemaRelations(connection, catalog, schema),
    );
    return Object.freeze({
      schema,
      tables: Object.freeze([]),
      unrecognized_tables: Object.freeze(existing.map((item) => item.name)),
    });
  }

  const unrecognized = await withUtcTimeZone(connection, () =>
    withTransaction(connection, async () => {
      const existing = await listSchemaRelations(connection, catalog, schema);
      const collisions = plans.flatMap((plan) => {
        const match = matchingExisting(existing, plan.conceptType);
        return match === undefined ? [] : [match];
      });
      if (collisions.length > 0 && options.overwrite !== true) {
        throw new TypedTableCollisionError(schema, collisions.map((item) => item.name).sort());
      }
      const unrecognizedTables = existing
        .filter((relation) => !plannedKeys.has(duckDbIdentifierKey(relation.name)))
        .map((relation) => relation.name);

      await connection.run(`CREATE SCHEMA IF NOT EXISTS ${qualifiedSchema(catalog, schema)}`);
      for (const plan of plans) {
        const existingRelation = matchingExisting(existing, plan.conceptType);
        const prior =
          existingRelation === undefined || existingRelation.kind === "view"
            ? { table: null, columns: {} }
            : await existingComments(connection, catalog, schema, existingRelation.name);
        if (existingRelation !== undefined) {
          await dropRelation(connection, catalog, schema, existingRelation);
        }
        await connection.run(ddl(plan, catalog, schema));
        await insertRows(connection, catalog, schema, plan, rows.get(plan.conceptType) ?? []);
        await populateTyped(connection, catalog, schema, plan);
        await applyComments(connection, catalog, schema, plan, prior);
      }
      return unrecognizedTables;
    }),
  );

  return Object.freeze({
    schema,
    tables: Object.freeze(plans.map((plan) => plan.conceptType)),
    unrecognized_tables: Object.freeze(unrecognized),
  });
}
