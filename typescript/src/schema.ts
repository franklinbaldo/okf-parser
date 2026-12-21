import path from "node:path";

import {
  type Bundle,
  type FrontmatterValue,
  type LoadOptions,
  OkfParserError,
  loadBundle,
} from "./core.js";
import {
  type LexemeKind,
  canClassifyAs,
  classifyLexemes,
} from "./lexemes.js";

export type CastKind = LexemeKind;
export type ZodImport = "zod" | "astro";

export type DeclaredLogicalType =
  | { readonly sql: string; readonly family: "integer"; readonly isJsSafeInteger: boolean }
  | {
      readonly sql: string;
      readonly family: "decimal";
      readonly precision: number;
      readonly scale: number;
    }
  | { readonly sql: string; readonly family: "list"; readonly element: DeclaredLogicalType }
  | {
      readonly sql: string;
      readonly family:
        | "string"
        | "boolean"
        | "float"
        | "date"
        | "timestamp"
        | "timestamptz"
        | "uuid"
        | "other";
    };

export type DeclaredTypesByType = Readonly<
  Record<string, Readonly<Record<string, DeclaredLogicalType>>>
>;

export interface SchemaOptions extends LoadOptions {
  readonly inferTypes?: boolean;
  readonly casts?: readonly string[];
  readonly declaredTypesByType?: DeclaredTypesByType;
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

export type JsonSchema = Readonly<Record<string, unknown>>;

export type ScalarKind = CastKind;

export type ContractNode =
  | { readonly kind: "scalar"; readonly scalar: ScalarKind; readonly declaredType?: DeclaredLogicalType }
  | { readonly kind: "literal"; readonly value: string }
  | { readonly kind: "object"; readonly fields: readonly FieldContract[] }
  | { readonly kind: "list"; readonly item: ContractNode; readonly itemNullable: boolean; readonly declaredType?: DeclaredLogicalType }
  | { readonly kind: "any" };

export interface FieldContract {
  readonly name: string;
  readonly required: boolean;
  readonly nullable: boolean;
  readonly value: ContractNode;
}

export interface TypeContract {
  readonly conceptType: string;
  readonly modelName: string;
  readonly root: Extract<ContractNode, { readonly kind: "object" }>;
}

interface CompileOptions {
  readonly inferTypes: boolean;
  readonly casts: ReadonlyMap<string, CastKind>;
  readonly declaredTypesByType: DeclaredTypesByType;
  readonly usedCasts: Set<string>;
}

const CAST_KINDS = new Set<CastKind>([
  "string",
  "boolean",
  "integer",
  "number",
  "date",
  "datetime",
]);
const IDENTIFIER_RE = /^[$_\p{ID_Start}][$\u200C\u200D_\p{ID_Continue}]*$/u;

export class SchemaExportError extends OkfParserError {
  constructor(code: string, message: string) {
    super(code, message);
  }
}

export class SchemaCastError extends SchemaExportError {
  constructor(message: string) {
    super("OKF_SCHEMA_CAST", message);
  }
}

export class SchemaNameCollisionError extends SchemaExportError {
  constructor(message: string) {
    super("OKF_SCHEMA_NAME_COLLISION", message);
  }
}

function assertNever(value: never): never {
  throw new TypeError(`unexpected discriminated union member: ${JSON.stringify(value)}`);
}

function parseCasts(specifications: readonly string[]): Map<string, CastKind> {
  const casts = new Map<string, CastKind>();
  for (const specification of specifications) {
    const separator = specification.lastIndexOf("=");
    const field = separator >= 0 ? specification.slice(0, separator).trim() : "";
    const rawKind = separator >= 0 ? specification.slice(separator + 1).trim().toLowerCase() : "";
    if (field === "" || !CAST_KINDS.has(rawKind as CastKind)) {
      throw new SchemaCastError(
        `invalid cast ${JSON.stringify(specification)}; expected FIELD=TYPE, where TYPE is ${[
          ...CAST_KINDS,
        ]
          .sort()
          .join(", ")}`,
      );
    }
    const kind = rawKind as CastKind;
    const previous = casts.get(field);
    if (previous !== undefined && previous !== kind) {
      throw new SchemaCastError(`field ${JSON.stringify(field)} has conflicting casts: ${previous} and ${kind}`);
    }
    casts.set(field, kind);
  }
  return casts;
}

function isRecord(value: FrontmatterValue): value is Readonly<Record<string, FrontmatterValue>> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function freezeDeclaredLogicalType(value: DeclaredLogicalType): DeclaredLogicalType {
  if (value.family === "list") {
    return Object.freeze({
      ...value,
      element: freezeDeclaredLogicalType(value.element),
    });
  }
  if (value.family === "decimal") {
    if (
      !Number.isSafeInteger(value.precision) ||
      value.precision <= 0 ||
      !Number.isSafeInteger(value.scale) ||
      value.scale < 0 ||
      value.scale > value.precision
    ) {
      throw new SchemaExportError(
        "OKF_SCHEMA_TYPE",
        `invalid DECIMAL precision/scale (${value.precision}, ${value.scale}) for ${JSON.stringify(value.sql)}`,
      );
    }
  }
  return Object.freeze({ ...value });
}

function freezeContractNode<T extends ContractNode>(node: T): T {
  switch (node.kind) {
    case "object":
      for (const field of node.fields) {
        freezeContractNode(field.value);
        Object.freeze(field);
      }
      Object.freeze(node.fields);
      break;
    case "list":
      freezeContractNode(node.item);
      break;
    case "scalar":
    case "literal":
    case "any":
      break;
    default:
      return assertNever(node);
  }
  return Object.freeze(node);
}

function declaredNode(declaredType: DeclaredLogicalType): ContractNode {
  const immutableDeclaredType = freezeDeclaredLogicalType(declaredType);
  switch (immutableDeclaredType.family) {
    case "list":
      return {
        kind: "list",
        item: declaredNode(immutableDeclaredType.element),
        itemNullable: false,
        declaredType: immutableDeclaredType,
      };
    case "boolean":
      return { kind: "scalar", scalar: "boolean", declaredType: immutableDeclaredType };
    case "integer":
      return { kind: "scalar", scalar: "integer", declaredType: immutableDeclaredType };
    case "float":
    case "decimal":
      return { kind: "scalar", scalar: "number", declaredType: immutableDeclaredType };
    case "date":
      return { kind: "scalar", scalar: "date", declaredType: immutableDeclaredType };
    case "timestamp":
    case "timestamptz":
      return { kind: "scalar", scalar: "datetime", declaredType: immutableDeclaredType };
    case "string":
    case "uuid":
    case "other":
      return { kind: "scalar", scalar: "string", declaredType: immutableDeclaredType };
    default:
      return assertNever(immutableDeclaredType);
  }
}

function scalarContract(
  values: readonly string[],
  fieldPath: string,
  options: CompileOptions,
): ContractNode {
  const explicit = options.casts.get(fieldPath);
  if (explicit !== undefined) {
    options.usedCasts.add(fieldPath);
    if (!canClassifyAs(values, explicit)) {
      const sample = values.find((value) => !canClassifyAs([value], explicit)) ?? values[0] ?? "";
      throw new SchemaCastError(
        `cannot cast ${JSON.stringify(fieldPath)} to ${explicit}: ${JSON.stringify(sample)} is incompatible`,
      );
    }
    return { kind: "scalar", scalar: explicit };
  }
  return { kind: "scalar", scalar: options.inferTypes ? classifyLexemes(values) : "string" };
}

function compileValue(
  values: readonly FrontmatterValue[],
  fieldPath: string,
  options: CompileOptions,
): ContractNode {
  const nonNull = values.filter((value): value is Exclude<FrontmatterValue, null> => value !== null);
  if (nonNull.length === 0) {
    const explicit = values.length > 0 ? options.casts.get(fieldPath) : undefined;
    return { kind: "scalar", scalar: explicit ?? "string" };
  }

  if (nonNull.every(isRecord)) {
    if (options.casts.has(fieldPath)) {
      throw new SchemaCastError(`cannot cast ${JSON.stringify(fieldPath)}: the field contains objects`);
    }
    return compileNestedObject(nonNull, fieldPath, options);
  }

  if (nonNull.every(Array.isArray)) {
    const items = nonNull.flatMap((value) => value);
    const itemNullable = items.some((item) => item === null);
    const item = compileValue(items, fieldPath, options);
    return { kind: "list", item, itemNullable };
  }

  if (nonNull.some((value) => Array.isArray(value) || isRecord(value))) {
    if (options.casts.has(fieldPath)) {
      throw new SchemaCastError(
        `cannot cast ${JSON.stringify(fieldPath)}: the field mixes scalar and structured values`,
      );
    }
    return { kind: "any" };
  }

  return scalarContract(nonNull.map(String), fieldPath, options);
}

function compileNestedObject(
  documents: readonly Readonly<Record<string, FrontmatterValue>>[],
  parentPath: string,
  options: CompileOptions,
): Extract<ContractNode, { readonly kind: "object" }> {
  const keys = new Set(documents.flatMap((document) => Object.keys(document)));
  const fields: FieldContract[] = [];
  for (const name of [...keys].sort((left, right) => left.localeCompare(right, "en"))) {
    const fieldPath = `${parentPath}.${name}`;
    const present = documents
      .filter((document) => Object.hasOwn(document, name))
      .map((document) => document[name])
      .filter((item): item is FrontmatterValue => item !== undefined);
    const required = present.length === documents.length;
    const nullable = present.some((value) => value === null);
    fields.push(Object.freeze({ name, required, nullable, value: compileValue(present, fieldPath, options) }));
  }
  return { kind: "object", fields: Object.freeze(fields) };
}

function asciiKey(name: string): string {
  return name.replace(/[A-Z]/gu, (character) => character.toLowerCase());
}

function applyObservedListNullability(
  node: ContractNode,
  observed: readonly FrontmatterValue[],
): ContractNode {
  if (node.kind !== "list") return node;
  const items = observed.filter(Array.isArray).flatMap((item) => item);
  return {
    ...node,
    item: applyObservedListNullability(node.item, items),
    itemNullable: items.some((item) => item === null),
  };
}

function compileRootObject(
  documents: readonly Readonly<Record<string, FrontmatterValue>>[],
  conceptType: string,
  options: CompileOptions,
): Extract<ContractNode, { readonly kind: "object" }> {
  const declaredColumns = options.declaredTypesByType[conceptType] ?? {};
  const declaredByKey = new Map<string, readonly [string, DeclaredLogicalType]>();
  for (const [declaredName, declaredType] of Object.entries(declaredColumns)) {
    const key = asciiKey(declaredName);
    const existing = declaredByKey.get(key);
    if (existing !== undefined && existing[0] !== declaredName) {
      throw new SchemaExportError(
        "OKF_SCHEMA_FIELD_COLLISION",
        `declared columns ${JSON.stringify(existing[0])} and ${JSON.stringify(declaredName)} collide under ASCII case folding`,
      );
    }
    declaredByKey.set(key, [declaredName, declaredType]);
  }

  const authoredByCanonical = new Map<string, string>();
  const keys = new Set<string>(["type", "title", "description"]);
  for (const [declaredName] of declaredByKey.values()) keys.add(declaredName);
  for (const document of documents) {
    for (const authored of Object.keys(document)) {
      const match = declaredByKey.get(asciiKey(authored));
      if (match === undefined) {
        keys.add(authored);
        continue;
      }
      const canonical = match[0];
      const previous = authoredByCanonical.get(canonical);
      if (previous !== undefined && previous !== authored) {
        throw new SchemaExportError(
          "OKF_SCHEMA_FIELD_COLLISION",
          `frontmatter fields ${JSON.stringify(previous)} and ${JSON.stringify(authored)} collide with declared column ${JSON.stringify(canonical)} under ASCII case folding`,
        );
      }
      authoredByCanonical.set(canonical, authored);
      keys.add(canonical);
    }
  }

  const fields: FieldContract[] = [];
  for (const name of [...keys].sort((left, right) => left.localeCompare(right, "en"))) {
    if (name === "type") {
      fields.push(
        Object.freeze({
          name,
          required: true,
          nullable: false,
          value: { kind: "literal", value: conceptType } as const,
        }),
      );
      continue;
    }
    const lookupName = authoredByCanonical.get(name) ?? name;
    const present = documents
      .filter((document) => Object.hasOwn(document, lookupName))
      .map((document) => document[lookupName])
      .filter((item): item is FrontmatterValue => item !== undefined);
    const required = documents.length > 0 && present.length === documents.length;
    const nullable = present.some((value) => value === null);
    const declared = options.casts.has(name) ? undefined : declaredColumns[name];
    let value: ContractNode;
    if (declared !== undefined) {
      value = applyObservedListNullability(declaredNode(declared), present);
    } else {
      value = compileValue(present, name, options);
    }
    fields.push(Object.freeze({ name, required, nullable, value }));
  }
  return { kind: "object", fields: Object.freeze(fields) };
}

function identifierName(value: string, suffix: string): string {
  const normalized = value.normalize("NFKC");
  const replaced = [...normalized]
    .map((character) => /[\p{L}\p{N}_]/u.test(character) ? character : "_")
    .join("")
    .replace(/^_+|_+$/gu, "");
  const parts = replaced.split("_").filter(Boolean);
  let name = parts.map((part) => `${[...part][0]?.toUpperCase() ?? ""}${[...part].slice(1).join("")}`).join("");
  if (name === "") name = "Concept";
  if (/^\p{N}/u.test(name)) name = `Concept${name}`;
  if (!IDENTIFIER_RE.test(name)) {
    const encoded = [...normalized].map((character) => `U${character.codePointAt(0)?.toString(16).toUpperCase().padStart(4, "0")}`).join("");
    name = encoded === "" ? "Concept" : `Concept${encoded}`;
  }
  return `${name}${suffix}`;
}

function uniqueNames(values: readonly string[], suffix: string): Map<string, string> {
  const names = new Map<string, string>();
  const owners = new Map<string, string>();
  for (const value of [...values].sort((left, right) => left.localeCompare(right, "en"))) {
    const name = identifierName(value, suffix);
    const previous = owners.get(name);
    if (previous !== undefined && previous !== value) {
      throw new SchemaNameCollisionError(
        `concept types ${JSON.stringify(previous)} and ${JSON.stringify(value)} both normalize to ${JSON.stringify(name)}`,
      );
    }
    names.set(value, name);
    owners.set(name, value);
  }
  return names;
}

function parseFrontmatterJson(value: string): Readonly<Record<string, FrontmatterValue>> {
  const parsed: unknown = JSON.parse(value);
  if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new SchemaExportError("OKF_SCHEMA_FRONTMATTER", "serialized frontmatter is not an object");
  }
  return parsed as Readonly<Record<string, FrontmatterValue>>;
}

export function compileBundleTypeContracts(bundle: Bundle, schemaOptions: SchemaOptions = {}): readonly TypeContract[] {
  const specifications = schemaOptions.casts ?? [];
  const options: CompileOptions = {
    inferTypes: schemaOptions.inferTypes ?? false,
    casts: parseCasts(specifications),
    declaredTypesByType: schemaOptions.declaredTypesByType ?? {},
    usedCasts: new Set(),
  };
  const byType = new Map<string, Array<Readonly<Record<string, FrontmatterValue>>>>();
  for (const concept of bundle.concepts) {
    const documents = byType.get(concept.conceptType) ?? [];
    documents.push(parseFrontmatterJson(concept.frontmatterJson));
    byType.set(concept.conceptType, documents);
  }
  const names = uniqueNames([...byType.keys()], "Concept");
  const contracts = [...byType]
    .sort(([left], [right]) => left.localeCompare(right, "en"))
    .map(([conceptType, documents]) =>
      Object.freeze({
        conceptType,
        modelName: names.get(conceptType) ?? identifierName(conceptType, "Concept"),
        root: freezeContractNode(compileRootObject(documents, conceptType, options)),
      }),
    );
  const unused = [...options.casts.keys()].filter((field) => !options.usedCasts.has(field));
  if (unused.length > 0) {
    throw new SchemaCastError(
      `cast field was not found in the bundle: ${unused.sort().map((field) => JSON.stringify(field)).join(", ")}`,
    );
  }
  return Object.freeze(contracts);
}

export async function compileTypeContracts(
  root: string | URL,
  options: SchemaOptions = {},
): Promise<readonly TypeContract[]> {
  const bundle = await loadBundle(root, options);
  return compileBundleTypeContracts(bundle, options);
}

function titleFor(name: string): string {
  return name.length === 0 ? name : `${name[0]?.toUpperCase() ?? ""}${name.slice(1)}`;
}

function declaredScalarSchema(declaredType: DeclaredLogicalType): JsonSchema {
  const base: Record<string, unknown> = { "x-okf-duckdb-type": declaredType.sql };
  switch (declaredType.family) {
    case "string":
      return { ...base, type: "string" };
    case "boolean":
      return { ...base, type: "boolean" };
    case "integer":
      return { ...base, type: "integer" };
    case "float":
      return { ...base, type: "number" };
    case "decimal":
      return {
        ...base,
        type: "number",
        ...(declaredType.scale > 0 ? { multipleOf: Number(`1e-${declaredType.scale}`) } : {}),
      };
    case "date":
      return { ...base, type: "string", format: "date" };
    case "timestamp":
      return { ...base, type: "string", "x-okf-temporal-kind": "timestamp-without-time-zone" };
    case "timestamptz":
      return { ...base, type: "string", format: "date-time" };
    case "uuid":
      return { ...base, type: "string", format: "uuid" };
    case "other":
      return base;
    case "list":
      throw new SchemaExportError("OKF_SCHEMA_TYPE", "list declaredType cannot appear on a scalar node");
    default:
      return assertNever(declaredType);
  }
}

function scalarSchema(kind: ScalarKind): JsonSchema {
  switch (kind) {
    case "boolean":
      return { type: "boolean" };
    case "integer":
      return { type: "integer" };
    case "number":
      return { type: "number" };
    case "date":
      return { type: "string", format: "date" };
    case "datetime":
      return { type: "string", format: "date-time" };
    case "string":
      return { type: "string" };
    default:
      return assertNever(kind);
  }
}

function nodeSchema(node: ContractNode): JsonSchema {
  switch (node.kind) {
    case "scalar":
      return node.declaredType === undefined
        ? scalarSchema(node.scalar)
        : declaredScalarSchema(node.declaredType);
    case "literal":
      return { type: "string", const: node.value };
    case "any":
      return {};
    case "list": {
      const item = node.itemNullable
        ? { anyOf: [nodeSchema(node.item), { type: "null" }] }
        : nodeSchema(node.item);
      return {
        type: "array",
        items: item,
        ...(node.declaredType === undefined ? {} : { "x-okf-duckdb-type": node.declaredType.sql }),
      };
    }
    case "object": {
      const properties: Record<string, JsonSchema> = {};
      const required: string[] = [];
      for (const field of node.fields) {
        const base = nodeSchema(field.value);
        properties[field.name] = {
          ...(field.nullable ? { anyOf: [base, { type: "null" }] } : base),
          title: titleFor(field.name),
        };
        if (field.required) required.push(field.name);
      }
      return {
        type: "object",
        properties,
        ...(required.length > 0 ? { required } : {}),
      };
    }
    default:
      return assertNever(node);
  }
}

export function exportBundleJsonSchema(
  bundle: Bundle,
  options: SchemaOptions = {},
): SchemaReport {
  const contracts = compileBundleTypeContracts(bundle, options);
  const schemas = Object.fromEntries(
    contracts.map((contract) => [
      contract.conceptType,
      { ...nodeSchema(contract.root), title: contract.modelName },
    ]),
  );
  return Object.freeze({
    root: path.resolve(bundle.root),
    total_types: contracts.length,
    inferred_types: options.inferTypes ?? false,
    casts: Object.freeze([...(options.casts ?? [])]),
    schemas: Object.freeze(schemas),
  });
}

export async function exportJsonSchema(
  root: string | URL,
  options: SchemaOptions = {},
): Promise<SchemaReport> {
  const bundle = await loadBundle(root, options);
  return exportBundleJsonSchema(bundle, options);
}

function declaredScalarZod(declaredType: DeclaredLogicalType): string {
  switch (declaredType.family) {
    case "integer":
      return declaredType.isJsSafeInteger
        ? "z.number().int()"
        : "z.union([z.number().int(), z.bigint()])";
    case "string":
      return "z.string()";
    case "boolean":
      return "z.boolean()";
    case "float":
      return "z.number()";
    case "decimal":
      return "z.string()";
    case "date":
      return "z.iso.date()";
    case "timestamp":
      return "z.string()";
    case "timestamptz":
      return "z.iso.datetime({ offset: true })";
    case "uuid":
      return "z.uuid()";
    case "other":
      return "z.unknown()";
    case "list":
      throw new SchemaExportError("OKF_SCHEMA_TYPE", "list declaredType cannot appear on a scalar node");
    default:
      return assertNever(declaredType);
  }
}

function scalarZod(kind: ScalarKind): string {
  switch (kind) {
    case "boolean":
      return "z.boolean()";
    case "integer":
      return "z.number().int()";
    case "number":
      return "z.number()";
    case "date":
      return "z.iso.date()";
    case "datetime":
      return "z.iso.datetime({ offset: true, local: true })";
    case "string":
      return "z.string()";
    default:
      return assertNever(kind);
  }
}

function nodeZod(node: ContractNode, indent = ""): string {
  switch (node.kind) {
    case "scalar":
      return node.declaredType === undefined
        ? scalarZod(node.scalar)
        : declaredScalarZod(node.declaredType);
    case "literal":
      return `z.literal(${JSON.stringify(node.value)})`;
    case "any":
      return "z.unknown()";
    case "list": {
      const item = `${nodeZod(node.item, indent)}${node.itemNullable ? ".nullable()" : ""}`;
      return `z.array(${item})`;
    }
    case "object": {
      const childIndent = `${indent}  `;
      const rows = node.fields.map((field) => {
        let rendered = nodeZod(field.value, childIndent);
        if (field.nullable) rendered += ".nullable()";
        if (!field.required) rendered += ".optional()";
        return `${childIndent}${JSON.stringify(field.name)}: ${rendered}`;
      });
      return `z.object({\n${rows.join(",\n")}\n${indent}})`;
    }
    default:
      return assertNever(node);
  }
}

export async function exportZod(
  root: string | URL,
  options: ZodOptions = {},
): Promise<string> {
  const bundle = await loadBundle(root, options);
  const contracts = compileBundleTypeContracts(bundle, options);
  const variableNames = uniqueNames(
    contracts.map((contract) => contract.conceptType),
    "Schema",
  );
  const zodImport = options.zodImport ?? "zod";
  if (zodImport !== "zod" && zodImport !== "astro") {
    throw new SchemaExportError(
      "OKF_SCHEMA_OPTIONS",
      `unsupported zodImport value: ${JSON.stringify(zodImport)}; expected "zod" or "astro"`,
    );
  }
  const importLine =
    zodImport === "astro"
      ? "import { z } from 'astro:content';"
      : "import { z } from 'zod';";
  const lines = ["// Generated by okf-parser", importLine, ""];
  for (const contract of contracts) {
    lines.push(
      `export const ${variableNames.get(contract.conceptType) ?? identifierName(contract.conceptType, "Schema")} = ${nodeZod(contract.root)};`,
      "",
    );
  }
  return lines.join("\n");
}