import { RelationalSchemaError, SpecTemplateError } from "./duckdb.js";
import { callRustProtocol } from "./rust-core.js";
import {
  RustCoreError,
  expectArray,
  expectBoolean,
  expectNonNegativeInt,
  expectObject,
  expectString,
  expectStringArray,
  resolveRoot,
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

export type GraphqlSchemaOptions = Omit<SchemaOptions, "relationalSchema" | "refs">;

export interface ZodOptions extends SchemaOptions {
  readonly zodImport?: ZodImport;
}

export interface SchemaReport {
  readonly root: string;
  readonly total_types: number;
  readonly inferred_types: boolean;
  readonly casts: readonly string[];
  readonly schemas: Readonly<Record<string, JsonSchema>>;
  readonly defs?: Readonly<Record<string, JsonSchema>>;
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
  io: (message: string) => new SchemaExportError(message),
  schema_cast: (message: string) => new SchemaCastError(message),
  schema_export: (message: string) => new SchemaExportError(message),
  schema_name_collision: (message: string) => new SchemaNameCollisionError(message),
  graphql_name_collision: (message: string) => new GraphqlNameCollisionError(message),
  schema_reference: (message: string) => new SchemaReferenceError(message),
  projection: (message: string) => new ProjectionError(message),
  spec_template: (message: string) => new SpecTemplateError(message),
  relational_schema: (message: string) => new RelationalSchemaError(message),
};

function validateSchemaOptions(
  target: "contracts" | "json" | "zod" | "graphql",
  options: SchemaOptions & { readonly zodImport?: ZodImport },
): void {
  if (target === "graphql") {
    if (options.relationalSchema !== undefined || options.refs !== undefined) {
      throw new SchemaExportError(
        "GraphQL schema export does not accept a relational schema or refs",
      );
    }
    if (options.zodImport !== undefined) {
      throw new SchemaExportError("zod_import is only valid for Zod schema output");
    }
    return;
  }
  if (target !== "zod" && options.zodImport !== undefined) {
    throw new SchemaExportError("zod_import is only valid for Zod schema output");
  }
  const refs = options.refs ?? "key";
  const zodImport = options.zodImport ?? "zod";
  if (refs !== "key" && refs !== "embed") {
    throw new SchemaExportError(`unsupported refs mode: ${JSON.stringify(refs)}`);
  }
  if (zodImport !== "zod" && zodImport !== "astro") {
    throw new SchemaExportError(`unsupported zod_import: ${JSON.stringify(zodImport)}`);
  }
  if (refs === "embed" && options.relationalSchema === undefined) {
    throw new SchemaExportError("refs='embed' requires a relational schema");
  }
}

function buildSchemaRequest(
  rootInput: string | URL,
  target: "contracts" | "json" | "zod" | "graphql",
  options: SchemaOptions & { readonly zodImport?: ZodImport },
): Record<string, unknown> {
  validateSchemaOptions(target, options);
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
  const inferTypes = options.inferTypes ?? false;
  const refs = options.refs ?? "key";
  const result = await callRustProtocol(
    "__schema",
    buildSchemaRequest(rootInput, "json", options),
    callOptions(options),
  );
  const rawSchemas = expectObject(result.schemas, "schemas");
  const schemas: Record<string, JsonSchema> = {};
  for (const [key, value] of Object.entries(rawSchemas)) {
    Object.defineProperty(schemas, key, {
      value: Object.freeze({ ...expectObject(value, `schemas.${key}`) }),
      enumerable: true,
      configurable: true,
      writable: true,
    });
  }
  const totalTypes = expectNonNegativeInt(result.total_types, "total_types");
  const schemaCount = Object.keys(schemas).length;
  if (totalTypes !== schemaCount) {
    throw new RustCoreError(
      `__schema report total_types (${totalTypes}) does not match schemas count (${schemaCount})`,
    );
  }
  const inferredTypes = expectBoolean(result.inferred_types, "inferred_types");
  if (inferredTypes !== inferTypes) {
    throw new RustCoreError(
      `__schema report inferred_types (${inferredTypes}) does not match inferTypes (${inferTypes})`,
    );
  }
  const report: {
    root: string;
    total_types: number;
    inferred_types: boolean;
    casts: readonly string[];
    schemas: Readonly<Record<string, JsonSchema>>;
    defs?: Readonly<Record<string, JsonSchema>>;
  } = {
    root: expectString(result.root, "root"),
    total_types: totalTypes,
    inferred_types: inferredTypes,
    casts: expectStringArray(result.casts, "casts"),
    schemas: Object.freeze(schemas),
  };
  if (Object.hasOwn(result, "defs")) {
    if (refs !== "embed") {
      throw new RustCoreError("__schema returned defs without refs='embed'");
    }
    const rawDefs = expectObject(result.defs, "defs");
    const defs: Record<string, JsonSchema> = {};
    for (const [key, value] of Object.entries(rawDefs)) {
      Object.defineProperty(defs, key, {
        value: Object.freeze({ ...expectObject(value, `defs.${key}`) }),
        enumerable: true,
        configurable: true,
        writable: true,
      });
    }
    if (Object.keys(defs).length !== schemaCount) {
      throw new RustCoreError(
        `__schema report defs count (${Object.keys(defs).length}) does not match schemas count (${schemaCount})`,
      );
    }
    report.defs = Object.freeze(defs);
  }
  return Object.freeze(report);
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
  options: GraphqlSchemaOptions = {},
): Promise<string> {
  const result = await callRustProtocol(
    "__schema",
    buildSchemaRequest(rootInput, "graphql", options),
    callOptions(options),
  );
  return expectString(result.sdl, "sdl");
}