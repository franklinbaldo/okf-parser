import { readFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { callRustProtocol, requireRustCore, rustLoadBundle } from "./rust-core.js";
import {
  RustCoreError,
  expectArray,
  expectBoolean,
  expectExactKeys,
  expectNonNegativeInt,
  expectObject,
  expectString,
  expectStringArray,
  resolveRoot,
  validateGraphSummaryInvariants,
} from "./wire.js";

export interface FrontmatterObject {
  readonly [key: string]: FrontmatterValue;
}

export interface FrontmatterArray extends ReadonlyArray<FrontmatterValue> {}

export type FrontmatterValue = string | null | FrontmatterArray | FrontmatterObject;

export interface JsonObject {
  readonly [key: string]: JsonValue;
}

export interface JsonArray extends ReadonlyArray<JsonValue> {}

export type JsonValue = string | number | boolean | null | JsonArray | JsonObject;

export type Severity = "error" | "warning";

export type LinkOrigin = "body";

export interface Diagnostic {
  readonly code: string;
  readonly severity: Severity;
  readonly path: string;
  readonly message: string;
}

export type ParsedTextResult =
  | {
      readonly frontmatter: Readonly<Record<string, FrontmatterValue>>;
      readonly frontmatterJson: string;
      readonly body: string;
      readonly sourceDigest: string;
      readonly parsedDigest: string;
    }
  | {
      readonly frontmatter: null;
      readonly frontmatterJson: null;
      readonly body: string;
      readonly sourceDigest: string;
      readonly parsedDigest: null;
    };

export interface ParsedDocument {
  readonly path: string;
  readonly frontmatter: Readonly<Record<string, FrontmatterValue>>;
  readonly frontmatterJson: string;
  readonly body: string;
  readonly conceptType: string;
  readonly title: string | null;
  readonly description: string | null;
  readonly sourceDigest: string;
  readonly parsedDigest: string;
}

export interface ConceptRecord {
  readonly conceptId: string;
  readonly logicalKey: string;
  readonly path: string;
  readonly conceptType: string;
  readonly title: string | null;
  readonly description: string | null;
  readonly sourceDigest: string;
  readonly parsedDigest: string;
  readonly frontmatterJson: string;
  readonly body: string;
}

export interface ReservedRecord {
  readonly path: string;
  readonly filename: "index.md" | "log.md";
  readonly body: string;
}

export interface LinkRecord {
  readonly sourceId: string;
  readonly rawTarget: string;
  readonly targetId: string | null;
  readonly exists: boolean;
  readonly origin: LinkOrigin;
}

export interface Bundle {
  readonly root: string;
  readonly concepts: readonly ConceptRecord[];
  readonly reserved: readonly ReservedRecord[];
  readonly links: readonly LinkRecord[];
  readonly diagnostics: readonly Diagnostic[];
  readonly markdownCount: number;
}

export interface MarkdownFacts {
  readonly links: readonly string[];
  readonly headings: readonly (readonly [number, string])[];
}

export interface LoadOptions {
  readonly exclude?: readonly string[];
  readonly readConcurrency?: number;
  readonly signal?: AbortSignal;
  readonly rustCore?: string;
}

export interface CheckOptions {
  readonly exclude?: readonly string[];
  readonly requireSpec?: string;
  readonly normativeSpec?: boolean;
  readonly classify?: boolean;
  readonly relationalSchema?: string;
  readonly signal?: AbortSignal;
  readonly rustCore?: string;
}

export interface ClassificationReport {
  readonly concepts: readonly string[];
  readonly reserved: readonly string[];
  readonly ignored: readonly string[];
  readonly invalid_or_untyped: readonly string[];
}

export interface CheckReport {
  readonly root: string;
  readonly conformant: boolean;
  readonly markdown_count: number;
  readonly concept_count: number;
  readonly reserved_count: number;
  readonly diagnostics: readonly Diagnostic[];
  readonly classification?: ClassificationReport;
}

export interface InventoryOptions {
  readonly exclude?: readonly string[];
  readonly digests?: boolean;
  readonly signal?: AbortSignal;
  readonly rustCore?: string;
}

export interface InventoryTypeCount {
  readonly concept_type: string;
  readonly concept_count: number;
}

export interface DigestRecord {
  readonly concept_id: string;
  readonly path: string;
  readonly source_digest: string;
  readonly parsed_digest: string;
}

export interface InventoryReport {
  readonly root: string;
  readonly types: readonly InventoryTypeCount[];
  readonly digests?: readonly DigestRecord[];
}

export interface GraphReport {
  readonly root: string;
  readonly nodes: number;
  readonly edges: number;
  readonly weakly_connected_components: number;
  readonly strongly_connected_components: number;
  readonly directed_acyclic: boolean;
}

export interface RenderDocumentInput {
  readonly frontmatter: Readonly<Record<string, FrontmatterValue>>;
  readonly body?: string;
}

export class OkfParserError extends Error {
  readonly code: string;

  constructor(code: string, message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = "OkfParserError";
    this.code = code;
  }
}

export class DocumentParseError extends OkfParserError {
  constructor(message: string, options?: ErrorOptions) {
    super("OKF_DOCUMENT_PARSE", message, options);
    this.name = "DocumentParseError";
  }
}

type SpecPolicy =
  | { readonly kind: "disabled" }
  | { readonly kind: "advisory"; readonly template: string }
  | { readonly kind: "normative"; readonly template: string };

const DEFAULT_READ_CONCURRENCY = 32;
const MAX_READ_CONCURRENCY = 256;
const PARSED_TEXT_KEYS = [
  "frontmatter",
  "frontmatter_json",
  "body",
  "source_digest",
  "parsed_digest",
] as const;
const utf8Decoder = new TextDecoder("utf-8", { fatal: true });

function protocolOptions(options: { readonly rustCore?: string; readonly signal?: AbortSignal }) {
  return {
    ...(options.rustCore === undefined ? {} : { rustCore: options.rustCore }),
    ...(options.signal === undefined ? {} : { signal: options.signal }),
  };
}

function resolveSpecPolicy(requireSpec: string | undefined, normativeSpec: boolean): SpecPolicy {
  if (requireSpec === undefined) {
    if (normativeSpec) {
      throw new OkfParserError("OKF_CHECK_OPTIONS", "normativeSpec requires requireSpec");
    }
    return { kind: "disabled" };
  }
  return normativeSpec
    ? { kind: "normative", template: requireSpec }
    : { kind: "advisory", template: requireSpec };
}

export function validateReadConcurrency(value?: number): number {
  const concurrency = value ?? DEFAULT_READ_CONCURRENCY;
  if (
    typeof concurrency !== "number" ||
    !Number.isSafeInteger(concurrency) ||
    concurrency < 1 ||
    concurrency > MAX_READ_CONCURRENCY
  ) {
    throw new OkfParserError(
      "OKF_READ_CONCURRENCY",
      "readConcurrency must be a safe integer between 1 and 256",
    );
  }
  return concurrency;
}

export function isReservedDocument(filePath: string): boolean {
  const base = path.basename(filePath);
  return base === "index.md" || base === "log.md";
}

export function compareDiagnostics(left: Diagnostic, right: Diagnostic): number {
  return [left.path, left.severity, left.code, left.message]
    .join("\u0000")
    .localeCompare([right.path, right.severity, right.code, right.message].join("\u0000"), "en");
}

function validateDiagnostic(value: unknown, label: string): Diagnostic {
  const item = expectObject(value, label);
  const severity = expectString(item.severity, `${label}.severity`);
  if (severity !== "error" && severity !== "warning") {
    throw new RustCoreError(`${label}.severity must be error or warning`);
  }
  return Object.freeze({
    code: expectString(item.code, `${label}.code`),
    severity,
    path: expectString(item.path, `${label}.path`),
    message: expectString(item.message, `${label}.message`),
  });
}

function optionalStringField(
  frontmatter: Readonly<Record<string, FrontmatterValue>>,
  key: string,
): string | null {
  const value = Object.hasOwn(frontmatter, key) ? frontmatter[key] : undefined;
  return typeof value === "string" ? value : null;
}

export async function loadBundle(
  rootInput: string | URL,
  options: LoadOptions = {},
): Promise<Bundle> {
  const readConcurrency = validateReadConcurrency(options.readConcurrency);
  const root = resolveRoot(rootInput);
  const executable = requireRustCore(
    options.rustCore === undefined ? {} : { explicit: options.rustCore },
  );
  return rustLoadBundle(root, executable, {
    readConcurrency,
    ...(options.exclude === undefined ? {} : { exclude: options.exclude }),
    ...(options.signal === undefined ? {} : { signal: options.signal }),
  });
}

export async function discoverMarkdown(
  rootInput: string | URL,
  options: {
    readonly exclude?: readonly string[];
    readonly rustCore?: string;
    readonly signal?: AbortSignal;
  } = {},
): Promise<readonly string[]> {
  const root = resolveRoot(rootInput);
  const result = await callRustProtocol(
    "__discover",
    { path: root, exclude: [...(options.exclude ?? [])] },
    protocolOptions(options),
  );
  const relatives = expectStringArray(result.paths, "paths");
  return Object.freeze(relatives.map((relative) => path.join(root, ...relative.split("/"))));
}

export async function parseTexts(
  documents: readonly { readonly text: string; readonly optional?: boolean }[],
  options: { readonly rustCore?: string; readonly signal?: AbortSignal } = {},
): Promise<readonly (ParsedTextResult | DocumentParseError)[]> {
  options.signal?.throwIfAborted();
  if (documents.length === 0) {
    if (options.rustCore !== undefined) {
      requireRustCore({ explicit: options.rustCore });
    }
    return Object.freeze([]);
  }
  const payload = {
    documents: documents.map((document) => ({
      text: document.text,
      optional: document.optional ?? false,
    })),
  };
  const result = await callRustProtocol("__parse", payload, protocolOptions(options));
  const rawDocuments = expectArray(result.documents, "documents");
  if (rawDocuments.length !== documents.length) {
    throw new RustCoreError(
      `__parse returned ${rawDocuments.length} results for ${documents.length} documents`,
    );
  }
  return Object.freeze(
    rawDocuments.map((entry, index): ParsedTextResult | DocumentParseError => {
      const label = `documents[${index}]`;
      const item = expectObject(entry, label);
      if (Object.hasOwn(item, "error")) {
        expectExactKeys(item, ["error"], label);
        return new DocumentParseError(expectString(item.error, `${label}.error`));
      }
      expectExactKeys(item, PARSED_TEXT_KEYS, label);
      const body = expectString(item.body, `${label}.body`);
      const sourceDigest = expectString(item.source_digest, `${label}.source_digest`);
      const hasFrontmatter = item.frontmatter !== null;
      const hasFrontmatterJson = item.frontmatter_json !== null;
      const hasParsedDigest = item.parsed_digest !== null;
      if (hasFrontmatter !== hasFrontmatterJson || hasFrontmatter !== hasParsedDigest) {
        throw new RustCoreError(
          `${label}: frontmatter, frontmatter_json, and parsed_digest must all be present or all be null`,
        );
      }
      if (!hasFrontmatter) {
        if (!(documents[index]?.optional ?? false)) {
          throw new RustCoreError(
            `${label}: __parse answered non-optional document without frontmatter, frontmatter_json, or parsed_digest`,
          );
        }
        return Object.freeze({
          frontmatter: null,
          frontmatterJson: null,
          body,
          sourceDigest,
          parsedDigest: null,
        });
      }
      return Object.freeze({
        frontmatter: expectObject(item.frontmatter, `${label}.frontmatter`) as Readonly<
          Record<string, FrontmatterValue>
        >,
        frontmatterJson: expectString(item.frontmatter_json, `${label}.frontmatter_json`),
        body,
        sourceDigest,
        parsedDigest: expectString(item.parsed_digest, `${label}.parsed_digest`),
      });
    }),
  );
}

export async function parseDocumentContent(
  content: string,
  docPath = "<memory>",
  options: { readonly rustCore?: string; readonly signal?: AbortSignal } = {},
): Promise<ParsedDocument> {
  const [parsed] = await parseTexts([{ text: content, optional: false }], options);
  if (parsed === undefined) {
    throw new RustCoreError(`${docPath}: missing parse response`);
  }
  if (parsed instanceof DocumentParseError) {
    throw parsed;
  }
  if (parsed.frontmatter === null) {
    throw new RustCoreError(
      `${docPath}: __parse answered non-optional document without frontmatter`,
    );
  }
  const rawType = Object.hasOwn(parsed.frontmatter, "type") ? parsed.frontmatter.type : undefined;
  const conceptType = typeof rawType === "string" ? rawType.trim() : "";
  if (conceptType === "") {
    throw new DocumentParseError(`${docPath}: frontmatter must contain a non-empty string 'type'`);
  }
  return Object.freeze({
    path: docPath,
    frontmatter: parsed.frontmatter,
    frontmatterJson: parsed.frontmatterJson,
    body: parsed.body,
    conceptType,
    title: optionalStringField(parsed.frontmatter, "title"),
    description: optionalStringField(parsed.frontmatter, "description"),
    sourceDigest: parsed.sourceDigest,
    parsedDigest: parsed.parsedDigest,
  });
}

export async function parseDocument(
  filePath: string | URL,
  options: { readonly rustCore?: string; readonly signal?: AbortSignal } = {},
): Promise<ParsedDocument> {
  options.signal?.throwIfAborted();
  const resolved = filePath instanceof URL ? fileURLToPath(filePath) : path.resolve(filePath);
  let raw: Buffer;
  try {
    raw = await readFile(resolved, options.signal === undefined ? undefined : { signal: options.signal });
  } catch (error) {
    if (options.signal?.aborted) options.signal.throwIfAborted();
    throw error;
  }
  options.signal?.throwIfAborted();
  let content: string;
  try {
    content = utf8Decoder.decode(raw);
  } catch (error) {
    throw new DocumentParseError(`${resolved}: document must be valid UTF-8`, { cause: error });
  }
  return parseDocumentContent(content, resolved, options);
}

export async function checkBundle(
  rootInput: string | URL,
  options: CheckOptions = {},
): Promise<CheckReport> {
  const root = resolveRoot(rootInput);
  const policy = resolveSpecPolicy(options.requireSpec, options.normativeSpec ?? false);
  const requireSpec = policy.kind === "disabled" ? null : policy.template;
  const normativeSpec = policy.kind === "normative";
  const wantClassify = options.classify ?? false;
  const result = await callRustProtocol(
    "__check",
    {
      path: root,
      exclude: [...(options.exclude ?? [])],
      require_spec: requireSpec,
      normative_spec: normativeSpec,
      classify: wantClassify,
      relational_schema: options.relationalSchema ?? null,
    },
    {
      ...protocolOptions(options),
      errors: {
        spec_template: (message) => new OkfParserError("OKF_SPEC_TEMPLATE", message),
        relational_schema: (message) => new OkfParserError("OKF_RELATIONAL_SCHEMA", message),
      },
    },
  );
  const diagnostics = Object.freeze(
    expectArray(result.diagnostics, "diagnostics").map((item, index) =>
      validateDiagnostic(item, `diagnostics[${index}]`),
    ),
  );
  const conformant = expectBoolean(result.conformant, "conformant");
  const expectedConformant = !diagnostics.some((item) => item.severity === "error");
  if (conformant !== expectedConformant) {
    throw new RustCoreError(
      `__check report conformant (${conformant}) contradicts diagnostics`,
    );
  }
  const markdownCount = expectNonNegativeInt(result.markdown_count, "markdown_count");
  const conceptCount = expectNonNegativeInt(result.concept_count, "concept_count");
  const reservedCount = expectNonNegativeInt(result.reserved_count, "reserved_count");
  if (conceptCount + reservedCount > markdownCount) {
    throw new RustCoreError(
      `__check report concept_count (${conceptCount}) + reserved_count (${reservedCount}) exceeds markdown_count (${markdownCount})`,
    );
  }
  const hasClassification = Object.hasOwn(result, "classification");
  if (hasClassification !== wantClassify) {
    throw new RustCoreError(
      `__check report classification presence (${hasClassification}) does not match classify (${wantClassify})`,
    );
  }
  const base: {
    root: string;
    conformant: boolean;
    markdown_count: number;
    concept_count: number;
    reserved_count: number;
    diagnostics: readonly Diagnostic[];
    classification?: ClassificationReport;
  } = {
    root: expectString(result.root, "root"),
    conformant,
    markdown_count: markdownCount,
    concept_count: conceptCount,
    reserved_count: reservedCount,
    diagnostics,
  };
  if (hasClassification) {
    const cls = expectObject(result.classification, "classification");
    const concepts = expectStringArray(cls.concepts, "classification.concepts");
    const reserved = expectStringArray(cls.reserved, "classification.reserved");
    const ignored = expectStringArray(cls.ignored, "classification.ignored");
    const invalidOrUntyped = expectStringArray(
      cls.invalid_or_untyped,
      "classification.invalid_or_untyped",
    );
    const seen = new Set<string>();
    for (const [bucket, items] of [
      ["concepts", concepts],
      ["reserved", reserved],
      ["ignored", ignored],
      ["invalid_or_untyped", invalidOrUntyped],
    ] as const) {
      for (const item of items) {
        if (seen.has(item)) {
          throw new RustCoreError(
            `__check classification path ${JSON.stringify(item)} appears in multiple buckets (duplicate in ${bucket})`,
          );
        }
        seen.add(item);
      }
    }
    base.classification = Object.freeze({
      concepts,
      reserved,
      ignored,
      invalid_or_untyped: invalidOrUntyped,
    });
  }
  return Object.freeze(base);
}

export async function inventoryBundle(
  rootInput: string | URL,
  options: InventoryOptions = {},
): Promise<InventoryReport> {
  const root = resolveRoot(rootInput);
  const wantDigests = options.digests ?? false;
  const result = await callRustProtocol(
    "__inventory",
    {
      path: root,
      exclude: [...(options.exclude ?? [])],
      digests: wantDigests,
    },
    protocolOptions(options),
  );
  const types = Object.freeze(
    expectArray(result.types, "types").map((entry, index) => {
      const item = expectObject(entry, `types[${index}]`);
      return Object.freeze({
        concept_type: expectString(item.concept_type, `types[${index}].concept_type`),
        concept_count: expectNonNegativeInt(item.concept_count, `types[${index}].concept_count`),
      });
    }),
  );
  const hasDigests = Object.hasOwn(result, "digests");
  if (hasDigests !== wantDigests) {
    throw new RustCoreError(
      `__inventory report digests presence (${hasDigests}) does not match digests (${wantDigests})`,
    );
  }
  const base: {
    root: string;
    types: readonly InventoryTypeCount[];
    digests?: readonly DigestRecord[];
  } = {
    root: expectString(result.root, "root"),
    types,
  };
  if (hasDigests) {
    base.digests = Object.freeze(
      expectArray(result.digests, "digests").map((entry, index) => {
        const item = expectObject(entry, `digests[${index}]`);
        return Object.freeze({
          concept_id: expectString(item.concept_id, `digests[${index}].concept_id`),
          path: expectString(item.path, `digests[${index}].path`),
          source_digest: expectString(item.source_digest, `digests[${index}].source_digest`),
          parsed_digest: expectString(item.parsed_digest, `digests[${index}].parsed_digest`),
        });
      }),
    );
  }
  return Object.freeze(base);
}

export async function graphBundle(
  rootInput: string | URL,
  options: {
    readonly exclude?: readonly string[];
    readonly rustCore?: string;
    readonly signal?: AbortSignal;
  } = {},
): Promise<GraphReport> {
  const root = resolveRoot(rootInput);
  const result = await callRustProtocol(
    "__graph",
    { path: root, exclude: [...(options.exclude ?? [])] },
    protocolOptions(options),
  );
  const summary: GraphReport = Object.freeze({
    root: expectString(result.root, "root"),
    nodes: expectNonNegativeInt(result.nodes, "nodes"),
    edges: expectNonNegativeInt(result.edges, "edges"),
    weakly_connected_components: expectNonNegativeInt(
      result.weakly_connected_components,
      "weakly_connected_components",
    ),
    strongly_connected_components: expectNonNegativeInt(
      result.strongly_connected_components,
      "strongly_connected_components",
    ),
    directed_acyclic: expectBoolean(result.directed_acyclic, "directed_acyclic"),
  });
  validateGraphSummaryInvariants(summary, "__graph");
  return summary;
}

export async function renderDocuments(
  documents: readonly RenderDocumentInput[],
  options: { readonly rustCore?: string; readonly signal?: AbortSignal } = {},
): Promise<readonly string[]> {
  options.signal?.throwIfAborted();
  if (documents.length === 0) {
    if (options.rustCore !== undefined) {
      requireRustCore({ explicit: options.rustCore });
    }
    return Object.freeze([]);
  }
  const result = await callRustProtocol(
    "__render",
    {
      documents: documents.map((document) => ({
        frontmatter: document.frontmatter,
        body: document.body ?? "",
      })),
    },
    protocolOptions(options),
  );
  const rendered = expectStringArray(result.documents, "documents");
  if (rendered.length !== documents.length) {
    throw new RustCoreError(
      `__render returned ${rendered.length} documents for ${documents.length} requests`,
    );
  }
  return rendered;
}
