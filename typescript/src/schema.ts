import path from "node:path";
import { fileURLToPath } from "node:url";

import { RelationalSchemaError, SpecTemplateError } from "./duckdb.js";
import { callRustProtocol } from "./rust-core.js";
import {
  expectArray,
  expectBoolean,
  expectNonNegativeInt,
  expectObject,
  expectString,
  expectStringArray,
} from "./wire.js";

export type ZodImport = "zod" | "astro";
export type RefsMode = "key" | "embed";
export type JsonSchema = Readonly<Record<string, unknown>>;

export interface SchemaOptions {
  readonly exclude?: readonly string[];
  readonly inferTypes?: boolean;
  readonly casts?: readonly string[];
  readonly specTemplate?: string;
  readonly relationalSchema?: string;
  readonly refs?: RefsMode;
  readonly rustCore?: string;
  readonly signal?: AbortSignal;
}

export interface ZodOptions extends SchemaOptions {
  readonly zodImport?: ZodImport;
}

export interface SchemaReport {
  readonly root: string;
  readonly total_types: number;
  readonly inferred_types: boolean;
  readonly casts: readonly string[];
  readonly schemas: Readonly<Record<string, JsonSchema>>;
}

export class SchemaCastError extends Error {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = "SchemaCastError";
  }
}

export class SchemaExportError extends Error {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = "SchemaExportError";
  }
}

export class SchemaNameCollisionError extends Error {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = "SchemaNameCollisionError";
  }
}

export class GraphqlNameCollisionError extends Error {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = "GraphqlNameCollisionError";
  }
}

export class SchemaReferenceError extends Error {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = "SchemaReferenceError";
  }
}

export class ProjectionError extends Error {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = "ProjectionError";
  }
}

const SCHEMA_ERROR_MAPPERS = {
  schema_cast: (message: string) => new SchemaCastError(message),
  schema_export: (message: string) => new SchemaExportError(message),
  schema_name_collision: (message: string) => new SchemaNameCollisionError(message),
  graphql_name_collision: (message: string) => new GraphqlNameCollisionError(message),
  schema_reference: (message: string) => new SchemaReferenceError(message),
  projection: (message: string) => new ProjectionError(message),
  spec_template: (message: string) => new SpecTemplateError(message),
  relational_schema: (message: string) => new RelationalSchemaError(message),
};

function resolveRoot(rootInput: string | URL): string {
  return path.resolve(rootInput instanceof URL ? fileURLToPath(rootInput) : rootInput);
}

function buildSchemaRequest(
  rootInput: string | URL,
  target: "contracts" | "json" | "zod" | "graphql",
  options: SchemaOptions & { readonly zodImport?: ZodImport },
): Record<string, unknown> {
  return {
    path: resolveRoot(rootInput),
    target,
    exclude: [...(options.exclude ?? [])],
    infer_types: options.inferTypes ?? false,
    casts: [...(options.casts ?? [])],
    zod_import: options.zodImport ?? "zod",
    spec_template: options.specTemplate ?? null,
    relational_schema: options.relationalSchema ?? null,
    refs: options.refs ?? "key",
  };
}

function callOptions(options: SchemaOptions) {
  return {
    ...(options.rustCore === undefined ? {} : { rustCore: options.rustCore }),
    ...(options.signal === undefined ? {} : { signal: options.signal }),
    errors: SCHEMA_ERROR_MAPPERS,
  };
}

export async function compileTypeContracts(
  rootInput: string | URL,
  options: SchemaOptions = {},
): Promise<readonly Readonly<Record<string, unknown>>[]> {
  const result = await callRustProtocol(
    "__schema",
    buildSchemaRequest(rootInput, "contracts", options),
    callOptions(options),
  );
  return Object.freeze(
    expectArray(result.contracts, "contracts").map((item, index) =>
      Object.freeze({ ...expectObject(item, `contracts[${index}]`) }),
    ),
  );
}

export async function exportJsonSchema(
  rootInput: string | URL,
  options: SchemaOptions = {},
): Promise<SchemaReport> {
  const result = await callRustProtocol(
    "__schema",
    buildSchemaRequest(rootInput, "json", options),
    callOptions(options),
  );
  const rawSchemas = expectObject(result.schemas, "schemas");
  const schemas: Record<string, JsonSchema> = {};
  for (const [key, value] of Object.entries(rawSchemas)) {
    schemas[key] = Object.freeze({ ...expectObject(value, `schemas.${key}`) });
  }
  return Object.freeze({
    root: expectString(result.root, "root"),
    total_types: expectNonNegativeInt(result.total_types, "total_types"),
    inferred_types: expectBoolean(result.inferred_types, "inferred_types"),
    casts: expectStringArray(result.casts, "casts"),
    schemas: Object.freeze(schemas),
  });
}

export async function exportZod(
  rootInput: string | URL,
  options: ZodOptions = {},
): Promise<string> {
  const result = await callRustProtocol(
    "__schema",
    buildSchemaRequest(rootInput, "zod", options),
    callOptions(options),
  );
  return expectString(result.text, "text");
}

export async function exportGraphql(
  rootInput: string | URL,
  options: SchemaOptions = {},
): Promise<string> {
  const result = await callRustProtocol(
    "__schema",
    buildSchemaRequest(rootInput, "graphql", options),
    callOptions(options),
  );
  return expectString(result.sdl, "sdl");
}