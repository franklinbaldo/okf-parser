import { readFile, readdir, lstat } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parsedDigest, sourceDigest } from "./digests.js";
import { type EngineSelection, resolveEngine, rustLoadBundle } from "./rust-core.js";

import MarkdownIt from "markdown-it";

import { missingTypeSpecs } from "./type-specs.js";
import { parseDocument as parseYamlDocument } from "yaml";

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

export interface Diagnostic {
  readonly code: string;
  readonly severity: Severity;
  readonly path: string;
  readonly message: string;
}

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
  readonly origin: string;
}

export interface Bundle {
  readonly root: string;
  readonly concepts: readonly ConceptRecord[];
  readonly reserved: readonly ReservedRecord[];
  readonly links: readonly LinkRecord[];
  readonly diagnostics: readonly Diagnostic[];
  readonly markdownCount: number;
}

export interface LoadOptions {
  readonly exclude?: readonly string[];
  readonly readConcurrency?: number;
  readonly signal?: AbortSignal;
  readonly rustCore?: string;
}

export function compareDiagnostics(left: Diagnostic, right: Diagnostic): number {
  return [left.path, left.severity, left.code, left.message]
    .join("\u0000")
    .localeCompare([right.path, right.severity, right.code, right.message].join("\u0000"), "en");
}

export interface CheckOptions extends LoadOptions {
  readonly requireSpec?: string;
  readonly normativeSpec?: boolean;
  readonly classify?: boolean;
}

export interface BundleClassification {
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
  readonly classification?: BundleClassification;
}

export interface InventoryOptions extends LoadOptions {
  readonly digests?: boolean;
}

export interface DigestRecord {
  readonly concept_id: string;
  readonly path: string;
  readonly source_digest: string;
  readonly parsed_digest: string;
}

export interface InventoryReport {
  readonly root: string;
  readonly types: readonly {
    readonly concept_type: string;
    readonly concept_count: number;
  }[];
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

export class OkfParserError extends Error {
  readonly code: string;
  readonly path?: string;
  readonly details?: Readonly<Record<string, JsonValue>>;

  constructor(
    code: string,
    message: string,
    options: {
      readonly path?: string;
      readonly details?: Readonly<Record<string, JsonValue>>;
      readonly cause?: unknown;
    } = {},
  ) {
    super(message, options.cause === undefined ? undefined : { cause: options.cause });
    this.name = new.target.name;
    this.code = code;
    if (options.path !== undefined) this.path = options.path;
    if (options.details !== undefined) this.details = options.details;
  }
}

export class DocumentParseError extends OkfParserError {
  constructor(message: string, options: { readonly path?: string; readonly cause?: unknown } = {}) {
    super("OKF_PARSE", message, options);
  }
}

export class ExclusionFileError extends OkfParserError {
  constructor(filePath: string, cause: unknown) {
    super("OKF_EXCLUSION_FILE", `cannot read exclusion file ${filePath}: ${messageOf(cause)}`, {
      path: filePath,
      cause,
    });
  }
}

const RESERVED_FILENAMES = new Set(["index.md", "log.md"]);
const IGNORED_DIRECTORIES = new Set([
  ".git",
  ".mypy_cache",
  ".pytest_cache",
  ".ruff_cache",
  ".ty_cache",
  ".venv",
  "node_modules",
]);
const markdown = new MarkdownIt("commonmark");
const DEFAULT_READ_CONCURRENCY = 32;
const MAX_READ_CONCURRENCY = 256;

export function validateReadConcurrency(value: number | undefined): number {
  const readConcurrency = value ?? DEFAULT_READ_CONCURRENCY;
  if (
    !Number.isSafeInteger(readConcurrency) ||
    readConcurrency < 1 ||
    readConcurrency > MAX_READ_CONCURRENCY
  ) {
    throw new OkfParserError(
      "OKF_READ_CONCURRENCY",
      `read concurrency must be an integer from 1 through ${MAX_READ_CONCURRENCY}`,
    );
  }
  return readConcurrency;
}

export function normalizeConceptType(rawType: FrontmatterValue | undefined): string {
  return typeof rawType === "string" ? rawType.trim() : "";
}

const nullTag = {
  tag: "tag:yaml.org,2002:null",
  default: true,
  test: /^(?:~|[Nn]ull|NULL)?$/,
  resolve: (): null => null,
  stringify: (): string => "null",
};

function isFrontmatterDelimiter(line: string): boolean {
  const content = line.endsWith("\n") ? line.slice(0, -1) : line;
  const normalized = content.endsWith("\r") ? content.slice(0, -1) : content;
  return normalized.startsWith("---") && /^[ \t]*$/u.test(normalized.slice(3));
}

export type FrontmatterSplit =
  | { readonly kind: "absent"; readonly body: string }
  | { readonly kind: "unterminated" }
  | { readonly kind: "present"; readonly yaml: string; readonly body: string };

export function splitFrontmatterSource(content: string): FrontmatterSplit {
  const normalized = content.startsWith("\uFEFF") ? content.slice(1) : content;
  const openingEnd = normalized.indexOf("\n");
  if (openingEnd < 0 || !isFrontmatterDelimiter(normalized.slice(0, openingEnd + 1))) {
    return { kind: "absent", body: normalized };
  }

  let cursor = openingEnd + 1;
  while (cursor <= normalized.length) {
    const newline = normalized.indexOf("\n", cursor);
    const lineEnd = newline < 0 ? normalized.length : newline + 1;
    if (isFrontmatterDelimiter(normalized.slice(cursor, lineEnd))) {
      let blockEnd = cursor;
      if (blockEnd > openingEnd + 1 && normalized[blockEnd - 1] === "\n") {
        blockEnd -= 1;
        if (blockEnd > openingEnd + 1 && normalized[blockEnd - 1] === "\r") blockEnd -= 1;
      }
      return {
        kind: "present",
        yaml: normalized.slice(openingEnd + 1, blockEnd),
        body: normalized.slice(lineEnd),
      };
    }
    if (newline < 0) break;
    cursor = lineEnd;
  }
  return { kind: "unterminated" };
}

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function errorCode(error: unknown): string | null {
  if (typeof error !== "object" || error === null || !("code" in error)) return null;
  return typeof error.code === "string" ? error.code : null;
}

async function readUtf8Bytes(filePath: string): Promise<readonly [Buffer, string]> {
  const bytes = await readFile(filePath);
  try {
    return [bytes, new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes)];
  } catch (error) {
    throw Object.assign(
      new DocumentParseError("document must be valid UTF-8", { path: filePath, cause: error }),
      { _byteLength: bytes.byteLength },
    );
  }
}

async function readUtf8(filePath: string): Promise<string> {
  const [, text] = await readUtf8Bytes(filePath);
  return text;
}

export type ReadUtf8Result =
  | {
      readonly ok: true;
      readonly filePath: string;
      readonly text: string;
      readonly byteLength: number;
      readonly error?: never;
    }
  | {
      readonly ok: false;
      readonly filePath: string;
      readonly text?: never;
      readonly byteLength: number | null;
      readonly error: unknown;
    };

async function readUtf8Result(filePath: string): Promise<ReadUtf8Result> {
  try {
    const [bytes, text] = await readUtf8Bytes(filePath);
    return { ok: true, filePath, text, byteLength: bytes.byteLength };
  } catch (error) {
    const byteLength =
      typeof error === "object" &&
      error !== null &&
      "_byteLength" in error &&
      typeof error._byteLength === "number"
        ? error._byteLength
        : null;
    return { ok: false, filePath, byteLength, error };
  }
}

export async function* readUtf8Ordered(
  paths: readonly string[],
  concurrency: number,
  signal?: AbortSignal,
  read: (filePath: string) => Promise<ReadUtf8Result> = readUtf8Result,
): AsyncGenerator<ReadUtf8Result> {
  if (!Number.isSafeInteger(concurrency) || concurrency < 1) {
    throw new OkfParserError(
      "OKF_READ_CONCURRENCY",
      "read concurrency must be a positive integer",
    );
  }
  const pending = new Map<number, Promise<ReadUtf8Result>>();
  let next = 0;

  const schedule = (): void => {
    signal?.throwIfAborted();
    while (next < paths.length && pending.size < concurrency) {
      const index = next;
      const filePath = paths[index];
      if (filePath !== undefined) pending.set(index, read(filePath));
      next += 1;
    }
  };

  try {
    signal?.throwIfAborted();
    schedule();
    for (let index = 0; index < paths.length; index += 1) {
      signal?.throwIfAborted();
      const result = await pending.get(index);
      signal?.throwIfAborted();
      pending.delete(index);
      schedule();
      if (result !== undefined) yield result;
    }
  } finally {
    for (const inFlight of pending.values()) {
      void inFlight.catch(() => undefined);
    }
    pending.clear();
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return false;
  const prototype = Object.getPrototypeOf(value) as object | null;
  return prototype === Object.prototype || prototype === null;
}

function validateFrontmatterValue(value: unknown, ancestors: WeakSet<object>): FrontmatterValue {
  if (value === null) return null;
  if (typeof value === "string") return value;
  if (typeof value !== "object") {
    throw new DocumentParseError("invalid YAML frontmatter: frontmatter contains an unsupported YAML value");
  }
  if (ancestors.has(value)) {
    throw new DocumentParseError("invalid YAML frontmatter: frontmatter contains a cyclic YAML anchor");
  }
  ancestors.add(value);
  try {
    if (Array.isArray(value)) {
      return Object.freeze(value.map((item) => validateFrontmatterValue(item, ancestors)));
    }
    if (value instanceof Map) {
      const output: Record<string, FrontmatterValue> = {};
      for (const [key, child] of value.entries()) {
        if (typeof key !== "string") {
          throw new DocumentParseError("frontmatter mapping keys must be strings");
        }
        output[key] = validateFrontmatterValue(child, ancestors);
      }
      return Object.freeze(output);
    }
    if (!isRecord(value)) {
      throw new DocumentParseError(
        "invalid YAML frontmatter: frontmatter contains an unsupported YAML value",
      );
    }
    const output: Record<string, FrontmatterValue> = {};
    for (const [key, child] of Object.entries(value)) {
      output[key] = validateFrontmatterValue(child, ancestors);
    }
    return Object.freeze(output);
  } finally {
    ancestors.delete(value);
  }
}

export function parseFrontmatterBlock(block: string): Readonly<Record<string, FrontmatterValue>> {
  const document = parseYamlDocument(block, {
    schema: "failsafe",
    merge: true,
    uniqueKeys: true,
    customTags: [nullTag],
  });
  if (document.errors.length > 0) {
    throw new DocumentParseError(`invalid YAML frontmatter: ${document.errors[0]?.message ?? "unknown error"}`);
  }
  const loaded: unknown = document.toJS({ maxAliasCount: 100, mapAsMap: true });
  if (loaded === null) return Object.freeze({});
  if (!(loaded instanceof Map) && !isRecord(loaded)) {
    throw new DocumentParseError("frontmatter must be a YAML mapping");
  }
  return validateFrontmatterValue(loaded, new WeakSet()) as Readonly<Record<string, FrontmatterValue>>;
}

function stableFrontmatter(value: FrontmatterValue): FrontmatterValue {
  if (Array.isArray(value)) return value.map(stableFrontmatter);
  if (value !== null && typeof value === "object") {
    return Object.fromEntries(
      Object.entries(value)
        .sort(([left], [right]) => left.localeCompare(right, "en"))
        .map(([key, child]) => [key, stableFrontmatter(child)]),
    );
  }
  return value;
}

function optionalText(frontmatter: Readonly<Record<string, FrontmatterValue>>, key: string): string | null {
  const value = frontmatter[key];
  return typeof value === "string" ? value : null;
}

export function parseDocumentContent(content: string, documentPath = "<memory>"): ParsedDocument {
  const sourceIdentity = sourceDigest(content);
  const split = splitFrontmatterSource(content);
  if (split.kind !== "present") {
    throw new DocumentParseError("concept must start with YAML frontmatter delimited by ---", {
      path: documentPath,
    });
  }
  const { yaml: frontmatterBlock, body } = split;
  let frontmatter: Readonly<Record<string, FrontmatterValue>>;
  try {
    frontmatter = parseFrontmatterBlock(frontmatterBlock);
  } catch (error) {
    if (error instanceof DocumentParseError) {
      throw new DocumentParseError(error.message, { path: documentPath, cause: error });
    }
    throw error;
  }
  const conceptType = normalizeConceptType(frontmatter.type);
  return Object.freeze({
    path: documentPath,
    frontmatter,
    frontmatterJson: JSON.stringify(stableFrontmatter(frontmatter)),
    body,
    conceptType,
    title: optionalText(frontmatter, "title"),
    description: optionalText(frontmatter, "description"),
    sourceDigest: sourceIdentity,
    parsedDigest: parsedDigest(frontmatter, body),
  });
}

export async function parseDocument(input: string | URL): Promise<ParsedDocument> {
  const filePath = input instanceof URL ? fileURLToPath(input) : input;
  let content: string;
  try {
    content = await readUtf8(filePath);
  } catch (error) {
    throw new DocumentParseError(messageOf(error), { path: filePath, cause: error });
  }
  return parseDocumentContent(content, filePath);
}

export function splitOptionalFrontmatter(
  content: string,
): readonly [Readonly<Record<string, FrontmatterValue>> | null, string] {
  const split = splitFrontmatterSource(content);
  switch (split.kind) {
    case "absent":
      return [null, split.body];
    case "unterminated":
      throw new DocumentParseError("invalid YAML frontmatter delimiters");
    case "present":
      return [parseFrontmatterBlock(split.yaml), split.body];
  }
}

export function isReservedDocument(filePath: string): boolean {
  return RESERVED_FILENAMES.has(path.basename(filePath));
}

export function isMarkdownFilename(name: string): boolean {
  return name.toLowerCase().endsWith(".md");
}

export function conceptId(bundleRoot: string, filePath: string): string {
  const relative = toPosix(path.relative(bundleRoot, filePath));
  return relative.slice(0, relative.length - path.extname(relative).length);
}

export interface MarkdownFacts {
  readonly links: readonly string[];
  readonly headings: readonly (readonly [number, string])[];
}

export function markdownFacts(body: string): MarkdownFacts {
  const links: string[] = [];
  const headings: Array<readonly [number, string]> = [];
  const tokens = markdown.parse(body, {});

  for (let index = 0; index < tokens.length; index += 1) {
    const token = tokens[index];
    if (token === undefined) continue;
    if (token.type === "heading_open") {
      const inline = tokens[index + 1];
      headings.push([Number(token.tag.slice(1)), inline?.type === "inline" ? inline.content : ""]);
    }

    const pending = [token];
    while (pending.length > 0) {
      const current = pending.pop();
      if (current === undefined) continue;
      if (current.children !== null) pending.push(...[...current.children].reverse());
      if (current.type !== "link_open") continue;
      const destination = current.attrGet("href");
      if (destination !== null) links.push(destination);
    }
  }

  return Object.freeze({
    links: Object.freeze(links),
    headings: Object.freeze(headings),
  });
}

export function iterMarkdownLinks(body: string): readonly string[] {
  return markdownFacts(body).links;
}

export function iterHeadings(body: string): readonly (readonly [number, string])[] {
  return markdownFacts(body).headings;
}

function localTargetPath(rawTarget: string): string | null {
  if (/^[A-Za-z][A-Za-z0-9+.-]*:/u.test(rawTarget) || rawTarget.startsWith("//")) return null;
  const undecoded = rawTarget.split(/[?#]/u, 1)[0] ?? "";
  if (undecoded === "") return null;
  try {
    return decodeURIComponent(undecoded);
  } catch {
    return null;
  }
}

export function hasMarkdownSuffix(rawTarget: string): boolean {
  const targetPath = localTargetPath(rawTarget);
  return targetPath !== null && isMarkdownFilename(targetPath);
}

export function looksLikeFrontmatterLink(value: string): boolean {
  return !/\s/u.test(value) && hasMarkdownSuffix(value);
}

export function resolveLocalTarget(
  bundleRoot: string,
  sourcePath: string,
  rawTarget: string,
): string | null {
  const targetPath = localTargetPath(rawTarget);
  if (targetPath === null || targetPath === "/") return null;
  const candidate = targetPath.startsWith("/")
    ? path.resolve(bundleRoot, `.${targetPath}`)
    : path.resolve(path.dirname(sourcePath), targetPath);
  const relative = path.relative(path.resolve(bundleRoot), candidate);
  if (
    relative === "" ||
    relative === ".." ||
    relative.startsWith(`..${path.sep}`) ||
    path.isAbsolute(relative)
  ) {
    return null;
  }
  return candidate;
}

function toPosix(value: string): string {
  return value.split(path.sep).join("/");
}

interface ExclusionRule {
  readonly expression: RegExp;
  readonly action: "exclude" | "include";
  readonly target: "any" | "directory_only";
}

type GlobLexerState =
  | { readonly kind: "normal" }
  | { readonly kind: "escaped" }
  | {
      readonly kind: "char_class";
      readonly startIndex: number;
      readonly negated: boolean;
      readonly content: string;
      readonly escaped: boolean;
      readonly hasAnyChar: boolean;
      readonly checkpointRaw: string;
      readonly checkpointRegex: string;
    };

interface CompiledSegment {
  readonly raw: string;
  readonly regex: string;
  readonly isDoubleStar: boolean;
}

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/gu, "\\$&");
}

function isEscapedAt(text: string, index: number): boolean {
  let backslashes = 0;
  for (let cursor = index - 1; cursor >= 0 && text[cursor] === "\\"; cursor -= 1) {
    backslashes += 1;
  }
  return backslashes % 2 === 1;
}

function stripTrailingSpace(pattern: string): string {
  let end = pattern.length;
  while (end > 0 && pattern[end - 1] === " ") {
    if (isEscapedAt(pattern, end - 1)) break;
    end -= 1;
  }
  return pattern.slice(0, end);
}

function escapeCharClassLiteral(character: string): string {
  return character === "]" || character === "\\" || character === "-" || character === "^" || character === "["
    ? `\\${character}`
    : character;
}

function compileGlobBody(line: string): { readonly anchored: boolean; readonly body: string } {
  const segments: CompiledSegment[] = [];
  let currentRaw = "";
  let currentRegex = "";
  let hasLeadingSlash = false;
  let state = { kind: "normal" } as GlobLexerState;

  const pushSegment = (): void => {
    segments.push({
      raw: currentRaw,
      regex: currentRegex,
      isDoubleStar: currentRaw === "**",
    });
    currentRaw = "";
    currentRegex = "";
  };

  for (let index = 0; index < line.length; index += 1) {
    const character = line[index] ?? "";
    const current = state;

    switch (current.kind) {
      case "escaped": {
        currentRaw += `\\${character}`;
        currentRegex += escapeRegExp(character);
        state = { kind: "normal" };
        break;
      }
      case "char_class": {
        if (character === "/") {
          index = current.startIndex;
          currentRaw = `${current.checkpointRaw}[`;
          currentRegex = `${current.checkpointRegex}\\[`;
          state = { kind: "normal" };
          break;
        }
        if (current.escaped) {
          state = {
            ...current,
            content: `${current.content}${escapeCharClassLiteral(character)}`,
            escaped: false,
            hasAnyChar: true,
          };
          break;
        }
        if (character === "\\") {
          state = { ...current, escaped: true };
          break;
        }
        if (!current.hasAnyChar && !current.negated && (character === "!" || character === "^")) {
          state = { ...current, negated: true };
          break;
        }
        if (character === "]" && !current.hasAnyChar) {
          state = {
            ...current,
            content: `${current.content}\\]`,
            hasAnyChar: true,
          };
          break;
        }
        if (character === "]" && current.hasAnyChar) {
          const classRegex = current.negated ? `[^/${current.content}]` : `[${current.content}]`;
          try {
            new RegExp(classRegex, "u");
          } catch {
            index = current.startIndex;
            currentRaw = `${current.checkpointRaw}[`;
            currentRegex = `${current.checkpointRegex}\\[`;
            state = { kind: "normal" };
            break;
          }
          currentRaw += `[${current.negated ? "!" : ""}${current.content}]`;
          currentRegex += classRegex;
          state = { kind: "normal" };
          break;
        }
        state = {
          ...current,
          content: `${current.content}${character}`,
          hasAnyChar: true,
        };
        break;
      }
      case "normal": {
        if (character === "/") {
          if (index === 0 && segments.length === 0 && currentRaw === "") {
            hasLeadingSlash = true;
          } else {
            pushSegment();
          }
          break;
        }
        if (character === "\\") {
          state = { kind: "escaped" };
          break;
        }
        if (character === "[") {
          state = {
            kind: "char_class",
            startIndex: index,
            negated: false,
            content: "",
            escaped: false,
            hasAnyChar: false,
            checkpointRaw: currentRaw,
            checkpointRegex: currentRegex,
          };
          break;
        }
        if (character === "*") {
          currentRaw += "*";
          currentRegex += "[^/]*";
          break;
        }
        if (character === "?") {
          currentRaw += "?";
          currentRegex += "[^/]";
          break;
        }
        currentRaw += character;
        currentRegex += escapeRegExp(character);
        break;
      }
    }

    if (index === line.length - 1 && state.kind === "char_class") {
      index = state.startIndex;
      currentRaw = `${state.checkpointRaw}[`;
      currentRegex = `${state.checkpointRegex}\\[`;
      state = { kind: "normal" };
    }
  }

  if (state.kind === "escaped") {
    currentRaw += "\\";
    currentRegex += "\\\\";
  }
  pushSegment();

  const anchored = hasLeadingSlash || segments.length > 1;
  let body = "";
  for (let index = 0; index < segments.length; index += 1) {
    const segment = segments[index];
    if (segment === undefined) continue;
    const last = index === segments.length - 1;
    if (segment.isDoubleStar) {
      // Absorb the following separator so `**/vendor` also matches `vendor`,
      // the zero-directory case.
      body += last ? ".*" : "(?:[^/]+/)*";
      continue;
    }
    body += segment.regex;
    if (!last) body += "/";
  }
  return { anchored, body };
}

function compilePattern(pattern: string): ExclusionRule | null {
  let line = stripTrailingSpace(pattern);
  if (line === "" || line.startsWith("#")) return null;
  const action: ExclusionRule["action"] = line.startsWith("!") ? "include" : "exclude";
  // A leading `\` escapes the `!` or `#` that would otherwise be syntax.
  if (action === "include" || (line.startsWith("\\") && (line[1] === "#" || line[1] === "!"))) {
    line = line.slice(1);
  }
  const directoryOnly = line.endsWith("/") && !isEscapedAt(line, line.length - 1);
  if (directoryOnly) line = line.slice(0, -1);
  if (line === "") return null;
  const target: ExclusionRule["target"] = directoryOnly ? "directory_only" : "any";
  // A separator anywhere but at the end anchors the pattern at the bundle
  // root; without one the pattern matches its name at any depth.
  const { anchored, body } = compileGlobBody(line);
  return Object.freeze({
    expression: new RegExp(`^(?:${anchored ? body : `(?:[^/]+/)*${body}`})$`, "u"),
    action,
    target,
  });
}

function ancestors(relative: string): readonly (readonly [string, boolean])[] {
  const segments = relative.split("/");
  return segments.map(
    (_, index) =>
      [segments.slice(0, index + 1).join("/"), index < segments.length - 1] as const,
  );
}

/**
 * `.gitignore` patterns that keep a subpath out of a bundle.
 *
 * Patterns follow `.gitignore`: a pattern without a separator matches its name
 * at any depth, a separator anchors it at the bundle root, a trailing `/`
 * matches directories only, `!` re-includes, and the last pattern that matches
 * a path decides its fate.
 *
 * One deliberate deviation: `.gitignore` cannot re-include a path whose parent
 * directory is excluded, because git prunes the walk. Here `vendor` followed by
 * `!vendor/knowledge` does re-include, since a negation that silently does
 * nothing is the surprise this module exists to prevent. Without any negation
 * the walk still prunes.
 */
export class ExclusionRules {
  readonly patterns: readonly string[];
  readonly #rules: readonly ExclusionRule[];

  constructor(patterns: readonly string[] = []) {
    this.patterns = Object.freeze([...patterns]);
    this.#rules = Object.freeze(
      patterns
        .map(compilePattern)
        .filter((rule): rule is ExclusionRule => rule !== null),
    );
  }

  static async read(root: string, extra: readonly string[] = []): Promise<ExclusionRules> {
    const exclusionPath = path.join(root, ".okfignore");
    const patterns: string[] = [];
    try {
      const text = await readUtf8(exclusionPath);
      const content = text.startsWith("\uFEFF") ? text.slice(1) : text;
      for (const raw of content.split("\n")) {
        const line = raw.replace(/\r$/u, "");
        if (compilePattern(line) !== null) patterns.push(line);
      }
    } catch (error) {
      if (errorCode(error) !== "ENOENT") throw new ExclusionFileError(exclusionPath, error);
    }
    patterns.push(...extra);
    return new ExclusionRules(patterns);
  }

  get hasNegation(): boolean {
    return this.#rules.some((rule) => rule.action === "include");
  }

  excludes(relative: string, options: { readonly isDir?: boolean } = {}): boolean {
    if (this.#rules.length === 0) return false;
    let excluded = false;
    for (const [ancestor, ancestorIsDir] of ancestors(relative)) {
      const isDir = ancestorIsDir || options.isDir === true;
      const decisive = this.#rules.filter(
        (rule) => (rule.target === "any" || isDir) && rule.expression.test(ancestor),
      );
      const last = decisive[decisive.length - 1];
      if (last !== undefined) excluded = last.action === "exclude";
    }
    return excluded;
  }
}

interface DiscoveredMarkdown {
  readonly included: readonly string[];
  readonly ignored: readonly string[];
}

async function discoverMarkdownDetailed(
  root: string,
  rules: ExclusionRules,
  signal?: AbortSignal,
  collectIgnored = false,
): Promise<DiscoveredMarkdown> {
  const prunes = !rules.hasNegation && !collectIgnored;
  const included: string[] = [];
  const ignored: string[] = [];

  async function walk(directory: string): Promise<void> {
    signal?.throwIfAborted();
    const entries = await readdir(directory, { withFileTypes: true });
    entries.sort((left, right) => left.name.localeCompare(right.name, "en"));
    for (const entry of entries) {
      signal?.throwIfAborted();
      const candidate = path.join(directory, entry.name);
      const relative = toPosix(path.relative(root, candidate));
      if (entry.isSymbolicLink()) continue;
      if (entry.isDirectory()) {
        if (prunes && rules.excludes(relative, { isDir: true })) continue;
        if (!IGNORED_DIRECTORIES.has(entry.name)) await walk(candidate);
      } else if (entry.isFile() && isMarkdownFilename(entry.name)) {
        if (rules.excludes(relative)) {
          if (collectIgnored) ignored.push(relative);
          continue;
        }
        included.push(candidate);
      }
    }
  }

  const stat = await lstat(root);
  if (!stat.isDirectory()) {
    throw new OkfParserError("OKF_NOT_DIRECTORY", `bundle root is not a directory: ${root}`);
  }
  await walk(root);
  return {
    included: Object.freeze(included.sort((left, right) => left.localeCompare(right, "en"))),
    ignored: Object.freeze(ignored.sort((left, right) => left.localeCompare(right, "en"))),
  };
}

async function discoverMarkdownWithRules(
  root: string,
  rules: ExclusionRules,
  signal?: AbortSignal,
): Promise<readonly string[]> {
  return (await discoverMarkdownDetailed(root, rules, signal, false)).included;
}

export async function discoverMarkdown(
  rootInput: string | URL,
  options: LoadOptions = {},
): Promise<readonly string[]> {
  const root = path.resolve(rootInput instanceof URL ? fileURLToPath(rootInput) : rootInput);
  const rules = await ExclusionRules.read(root, options.exclude ?? []);
  return discoverMarkdownWithRules(root, rules, options.signal);
}

function diagnostic(
  code: string,
  severity: Severity,
  diagnosticPath: string,
  message: string,
): Diagnostic {
  return Object.freeze({ code, severity, path: diagnosticPath, message });
}

function hasTitle(facts: MarkdownFacts): boolean {
  return facts.headings.some(([level, text]) => level === 1 && text.trim() !== "");
}

function isRealIsoDate(value: string): boolean {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/u.exec(value);
  if (match === null) return false;
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  if (year < 1 || month < 1 || month > 12 || day < 1) return false;
  return day <= new Date(Date.UTC(year, month, 0)).getUTCDate();
}

function validateIndex(root: string, filePath: string, text: string): readonly [string, Diagnostic[]] {
  const relative = toPosix(path.relative(root, filePath));
  const diagnostics: Diagnostic[] = [];
  let frontmatter: Readonly<Record<string, FrontmatterValue>> | null;
  let body: string;
  try {
    [frontmatter, body] = splitOptionalFrontmatter(text);
  } catch (error) {
    return [text, [diagnostic("OKF004", "error", relative, messageOf(error))]];
  }
  if (frontmatter !== null) {
    if (path.dirname(filePath) !== root) {
      diagnostics.push(
        diagnostic("OKF004", "error", relative, "only the bundle-root index.md may contain frontmatter"),
      );
    } else if (Object.keys(frontmatter).some((key) => key !== "okf_version")) {
      diagnostics.push(
        diagnostic("OKF004", "error", relative, "root index.md frontmatter may contain only okf_version"),
      );
    }
  }
  const facts = markdownFacts(body);
  if (!hasTitle(facts)) {
    diagnostics.push(
      diagnostic("OKF005", "error", relative, "index.md must contain at least one level-one section"),
    );
  }
  return [body, diagnostics];
}

function validateLog(root: string, filePath: string, text: string): readonly [string, Diagnostic[]] {
  const relative = toPosix(path.relative(root, filePath));
  const diagnostics: Diagnostic[] = [];
  let frontmatter: Readonly<Record<string, FrontmatterValue>> | null;
  let body: string;
  try {
    [frontmatter, body] = splitOptionalFrontmatter(text);
  } catch (error) {
    return [text, [diagnostic("OKF006", "error", relative, messageOf(error))]];
  }
  if (frontmatter !== null) {
    diagnostics.push(diagnostic("OKF006", "error", relative, "log.md must not contain frontmatter"));
  }
  const facts = markdownFacts(body);
  if (!hasTitle(facts)) {
    diagnostics.push(diagnostic("OKF007", "error", relative, "log.md must contain a level-one title"));
  }
  const parsedDates: string[] = [];
  for (const [level, heading] of facts.headings) {
    if (level !== 2) continue;
    if (!/^\d{4}-\d{2}-\d{2}$/u.test(heading)) {
      diagnostics.push(
        diagnostic("OKF008", "error", relative, `log date heading must use YYYY-MM-DD: ${heading}`),
      );
    } else if (!isRealIsoDate(heading)) {
      diagnostics.push(
        diagnostic("OKF008", "error", relative, `log date heading is not a real date: ${heading}`),
      );
    } else {
      parsedDates.push(heading);
    }
  }
  const sortedDates = [...parsedDates].sort().reverse();
  if (parsedDates.some((value, index) => value !== sortedDates[index])) {
    diagnostics.push(
      diagnostic("OKF009", "error", relative, "log date groups must be ordered newest first"),
    );
  }
  return [body, diagnostics];
}

type FileLoadCategory = "concept" | "reserved" | "invalid_or_untyped";

interface BundleClassificationSnapshot {
  readonly fileCategories: ReadonlyMap<string, FileLoadCategory>;
  readonly ignored: readonly string[];
  readonly hasIgnoredSnapshot: boolean;
}

const bundleClassificationData = new WeakMap<Bundle, BundleClassificationSnapshot>();

async function loadBundleNative(
  root: string,
  readConcurrency: number,
  options: Omit<LoadOptions, "rustCore" | "readConcurrency">,
  collectIgnored: boolean,
): Promise<Bundle> {
  const rules = await ExclusionRules.read(root, options.exclude ?? []);
  const discovered = await discoverMarkdownDetailed(root, rules, options.signal, collectIgnored);
  const paths = discovered.included;
  const knownPaths = new Set(paths.map((item) => path.resolve(item)));
  const concepts: ConceptRecord[] = [];
  const reserved: ReservedRecord[] = [];
  const links: LinkRecord[] = [];
  const diagnostics: Diagnostic[] = [];
  const fileCategories = new Map<string, FileLoadCategory>();

  const appendConcept = (
    filePath: string,
    relative: string,
    parsed: ParsedDocument,
    facts: MarkdownFacts,
  ): void => {
    if (parsed.conceptType === "") {
      fileCategories.set(relative, "invalid_or_untyped");
      diagnostics.push(
        diagnostic("OKF002", "error", relative, "frontmatter must contain a non-empty string type"),
      );
    } else {
      fileCategories.set(relative, "concept");
    }
    const sourceId = conceptId(root, filePath);
    for (const rawTarget of facts.links) {
      const origin = "body";
      const resolved = resolveLocalTarget(root, filePath, rawTarget);
      if (resolved === null || !hasMarkdownSuffix(rawTarget)) continue;
      const exists = knownPaths.has(resolved);
      const targetId = exists && !isReservedDocument(resolved) ? conceptId(root, resolved) : null;
      links.push(Object.freeze({ sourceId, rawTarget, targetId, exists, origin }));
      if (!exists) {
        diagnostics.push(
          diagnostic("OKF101", "warning", relative, `local Markdown link does not resolve: ${rawTarget}`),
        );
      }
    }
    concepts.push(
      Object.freeze({
        conceptId: sourceId,
        logicalKey: sourceId,
        path: relative,
        conceptType: parsed.conceptType,
        title: parsed.title,
        description: parsed.description,
        sourceDigest: parsed.sourceDigest,
        parsedDigest: parsed.parsedDigest,
        frontmatterJson: parsed.frontmatterJson,
        body: parsed.body,
      }),
    );
  };

  for await (const loaded of readUtf8Ordered(paths, readConcurrency, options.signal)) {
    options.signal?.throwIfAborted();
    const { filePath } = loaded;
    const relative = toPosix(path.relative(root, filePath));
    if (!loaded.ok) {
      const reservedDoc = isReservedDocument(filePath);
      fileCategories.set(relative, reservedDoc ? "reserved" : "invalid_or_untyped");
      diagnostics.push(
        diagnostic(
          reservedDoc ? "OKF003" : "OKF001",
          "error",
          relative,
          messageOf(loaded.error),
        ),
      );
      continue;
    }
    if (isReservedDocument(filePath)) {
      fileCategories.set(relative, "reserved");
      const [body, reservedDiagnostics] =
        path.basename(filePath) === "index.md"
          ? validateIndex(root, filePath, loaded.text)
          : validateLog(root, filePath, loaded.text);
      diagnostics.push(...reservedDiagnostics);
      reserved.push(
        Object.freeze({
          path: relative,
          filename: path.basename(filePath) as "index.md" | "log.md",
          body,
        }),
      );
      continue;
    }

    let parsed: ParsedDocument;
    try {
      parsed = parseDocumentContent(loaded.text, filePath);
    } catch (error) {
      fileCategories.set(relative, "invalid_or_untyped");
      diagnostics.push(diagnostic("OKF001", "error", relative, messageOf(error)));
      continue;
    }
    appendConcept(filePath, relative, parsed, markdownFacts(parsed.body));
  }

  diagnostics.sort(compareDiagnostics);
  const bundle: Bundle = Object.freeze({
    root,
    concepts: Object.freeze(concepts),
    reserved: Object.freeze(reserved),
    links: Object.freeze(links),
    diagnostics: Object.freeze(diagnostics),
    markdownCount: paths.length,
  });
  bundleClassificationData.set(bundle, {
    fileCategories,
    ignored: discovered.ignored,
    hasIgnoredSnapshot: collectIgnored,
  });
  return bundle;
}

export async function loadBundleWithSelection(
  rootInput: string | URL,
  selection: EngineSelection,
  options: Omit<LoadOptions, "rustCore"> = {},
  collectIgnored = false,
): Promise<Bundle> {
  const root = path.resolve(rootInput instanceof URL ? fileURLToPath(rootInput) : rootInput);
  const readConcurrency = validateReadConcurrency(options.readConcurrency);
  const resolved = resolveEngine(selection);
  switch (resolved.kind) {
    case "native":
      return loadBundleNative(root, readConcurrency, options, collectIgnored);
    case "rust":
      return rustLoadBundle(root, resolved.executable, {
        readConcurrency,
        ...(options.exclude === undefined ? {} : { exclude: options.exclude }),
        ...(options.signal === undefined ? {} : { signal: options.signal }),
      });
  }
}

export async function loadBundle(
  rootInput: string | URL,
  options: LoadOptions = {},
): Promise<Bundle> {
  const selection: EngineSelection =
    options.rustCore === undefined
      ? { kind: "native" }
      : { kind: "rust", rustBinary: options.rustCore };
  const { rustCore: _rustCore, ...rest } = options;
  return loadBundleWithSelection(rootInput, selection, rest);
}

async function classifyLoadedBundle(
  bundle: Bundle,
  options: CheckOptions,
): Promise<BundleClassification> {
  const sorted = (values: Iterable<string>): readonly string[] =>
    Object.freeze([...values].sort((left, right) => left.localeCompare(right, "en")));

  const recorded = bundleClassificationData.get(bundle);
  if (recorded !== undefined) {
    const concepts: string[] = [];
    const reserved: string[] = [];
    const invalidOrUntyped: string[] = [];
    for (const [relative, category] of recorded.fileCategories) {
      switch (category) {
        case "concept":
          concepts.push(relative);
          break;
        case "reserved":
          reserved.push(relative);
          break;
        case "invalid_or_untyped":
          invalidOrUntyped.push(relative);
          break;
      }
    }
    let ignored: readonly string[];
    if (recorded.hasIgnoredSnapshot) {
      ignored = recorded.ignored;
    } else {
      const candidates = await discoverMarkdownWithRules(
        bundle.root,
        new ExclusionRules(),
        options.signal,
      );
      ignored = sorted(
        candidates
          .map((candidate) => toPosix(path.relative(bundle.root, candidate)))
          .filter((relative) => !recorded.fileCategories.has(relative)),
      );
    }
    return Object.freeze({
      concepts: sorted(concepts),
      reserved: sorted(reserved),
      ignored,
      invalid_or_untyped: sorted(invalidOrUntyped),
    });
  }

  const candidates = await discoverMarkdownWithRules(
    bundle.root,
    new ExclusionRules(),
    options.signal,
  );
  const allConcepts = new Set(bundle.concepts.map((concept) => concept.path));
  const concepts = new Set(
    bundle.concepts
      .filter((concept) => concept.conceptType !== "")
      .map((concept) => concept.path),
  );
  const recordedReserved = new Set(bundle.reserved.map((item) => item.path));
  const diagnosticPaths = new Set(bundle.diagnostics.map((item) => item.path));
  const active = new Set([...allConcepts, ...recordedReserved, ...diagnosticPaths]);
  const reserved = new Set(
    [...active].filter((relative) => isReservedDocument(path.join(bundle.root, relative))),
  );
  const candidatePaths = new Set(
    candidates.map((candidate) => toPosix(path.relative(bundle.root, candidate))),
  );

  return Object.freeze({
    concepts: sorted(concepts),
    reserved: sorted(reserved),
    ignored: sorted([...candidatePaths].filter((relative) => !active.has(relative))),
    invalid_or_untyped: sorted(
      [...active].filter((relative) => !concepts.has(relative) && !reserved.has(relative)),
    ),
  });
}

type SpecPolicy =
  | { readonly kind: "disabled" }
  | { readonly kind: "advisory"; readonly template: string }
  | { readonly kind: "normative"; readonly template: string };

function resolveSpecPolicy(
  requireSpec: string | undefined,
  normativeSpec: boolean | undefined,
): SpecPolicy {
  if (requireSpec === undefined) {
    if (normativeSpec === true) {
      throw new OkfParserError("OKF_SPEC_TEMPLATE", "normativeSpec requires requireSpec");
    }
    return { kind: "disabled" };
  }
  return normativeSpec === true
    ? { kind: "normative", template: requireSpec }
    : { kind: "advisory", template: requireSpec };
}

export async function checkBundle(
  root: string | URL,
  options: CheckOptions = {},
): Promise<CheckReport> {
  const specPolicy = resolveSpecPolicy(options.requireSpec, options.normativeSpec);
  const selection: EngineSelection =
    options.rustCore === undefined
      ? { kind: "native" }
      : { kind: "rust", rustBinary: options.rustCore };
  const { rustCore: _rustCore, ...rest } = options;
  const bundle = await loadBundleWithSelection(root, selection, rest, options.classify === true);
  const diagnostics = [...bundle.diagnostics];
  if (specPolicy.kind !== "disabled") {
    diagnostics.push(
      ...(await missingTypeSpecs(
        bundle.root,
        bundle.concepts.map((concept) => concept.conceptType),
        specPolicy.template,
        { normative: specPolicy.kind === "normative" },
      )),
    );
    diagnostics.sort(compareDiagnostics);
  }
  const classification =
    options.classify === true ? await classifyLoadedBundle(bundle, options) : undefined;
  return Object.freeze({
    root: bundle.root,
    conformant: !diagnostics.some((item) => item.severity === "error"),
    markdown_count: bundle.markdownCount,
    concept_count: bundle.concepts.length,
    reserved_count: bundle.reserved.length,
    diagnostics: Object.freeze(diagnostics),
    ...(classification === undefined ? {} : { classification }),
  });
}

export async function inventoryBundle(
  root: string | URL,
  options: InventoryOptions = {},
): Promise<InventoryReport> {
  const bundle = await loadBundle(root, options);
  const counts = new Map<string, number>();
  for (const concept of bundle.concepts) {
    counts.set(concept.conceptType, (counts.get(concept.conceptType) ?? 0) + 1);
  }
  const digests = options.digests === true
    ? Object.freeze(
        bundle.concepts
          .map((concept) => Object.freeze({
            concept_id: concept.conceptId,
            path: concept.path,
            source_digest: concept.sourceDigest,
            parsed_digest: concept.parsedDigest,
          }))
          .sort((left, right) => left.path.localeCompare(right.path, "en")),
      )
    : undefined;
  return Object.freeze({
    root: bundle.root,
    types: Object.freeze(
      [...counts]
        .sort(([left], [right]) => left.localeCompare(right, "en"))
        .map(([concept_type, concept_count]) => Object.freeze({ concept_type, concept_count })),
    ),
    ...(digests === undefined ? {} : { digests }),
  });
}

function graphNodes(bundle: Bundle): readonly string[] {
  return bundle.concepts.map((item) => item.conceptId);
}

function graphEdges(bundle: Bundle): readonly (readonly [string, string])[] {
  const nodes = new Set(graphNodes(bundle));
  return bundle.links.flatMap((link) =>
    link.targetId !== null && nodes.has(link.sourceId) && nodes.has(link.targetId)
      ? [[link.sourceId, link.targetId] as const]
      : [],
  );
}

function adjacency(nodes: readonly string[], edges: readonly (readonly [string, string])[]): Map<string, string[]> {
  const result = new Map(nodes.map((node) => [node, [] as string[]]));
  for (const [source, target] of edges) result.get(source)?.push(target);
  for (const targets of result.values()) targets.sort((left, right) => left.localeCompare(right, "en"));
  return result;
}

function weakComponentCount(nodes: readonly string[], edges: readonly (readonly [string, string])[]): number {
  const neighbors = new Map(nodes.map((node) => [node, new Set<string>()]));
  for (const [source, target] of edges) {
    neighbors.get(source)?.add(target);
    neighbors.get(target)?.add(source);
  }
  const visited = new Set<string>();
  let count = 0;
  for (const node of nodes) {
    if (visited.has(node)) continue;
    count += 1;
    const stack = [node];
    while (stack.length > 0) {
      const current = stack.pop();
      if (current === undefined || visited.has(current)) continue;
      visited.add(current);
      stack.push(...(neighbors.get(current) ?? []));
    }
  }
  return count;
}

type VisitState = "on_stack" | "settled";

interface TarjanFrame {
  readonly node: string;
  readonly neighbors: readonly string[];
  neighborIndex: number;
}

interface TarjanSummary {
  readonly stronglyConnectedComponents: number;
  readonly directedAcyclic: boolean;
}

function analyzeDirectedGraph(
  nodes: readonly string[],
  edges: readonly (readonly [string, string])[],
): TarjanSummary {
  const graph = adjacency(nodes, edges);
  let nextIndex = 0;
  let components = 0;
  let hasCycle = false;

  const tarjanStack: string[] = [];
  const visitState = new Map<string, VisitState>();
  const indexes = new Map<string, number>();
  const lowLinks = new Map<string, number>();
  const frames: TarjanFrame[] = [];

  const enter = (node: string): void => {
    const nodeIndex = nextIndex;
    nextIndex += 1;
    indexes.set(node, nodeIndex);
    lowLinks.set(node, nodeIndex);
    tarjanStack.push(node);
    visitState.set(node, "on_stack");
    frames.push({
      node,
      neighbors: graph.get(node) ?? [],
      neighborIndex: 0,
    });
  };

  for (const start of nodes) {
    if (visitState.has(start)) continue;
    enter(start);

    while (frames.length > 0) {
      const frame = frames[frames.length - 1];
      if (frame === undefined) break;
      if (frame.neighborIndex < frame.neighbors.length) {
        const target = frame.neighbors[frame.neighborIndex];
        frame.neighborIndex += 1;
        if (target === undefined) continue;
        if (target === frame.node) hasCycle = true;

        const targetState = visitState.get(target);
        if (targetState === undefined) {
          enter(target);
        } else if (targetState === "on_stack") {
          lowLinks.set(
            frame.node,
            Math.min(lowLinks.get(frame.node) ?? 0, indexes.get(target) ?? 0),
          );
        }
        continue;
      }

      frames.pop();
      const parent = frames[frames.length - 1];
      if (parent !== undefined) {
        lowLinks.set(
          parent.node,
          Math.min(lowLinks.get(parent.node) ?? 0, lowLinks.get(frame.node) ?? 0),
        );
      }

      if (lowLinks.get(frame.node) === indexes.get(frame.node)) {
        let size = 0;
        while (tarjanStack.length > 0) {
          const member = tarjanStack.pop();
          if (member === undefined) break;
          visitState.set(member, "settled");
          size += 1;
          if (member === frame.node) break;
        }
        if (size > 1) hasCycle = true;
        components += 1;
      }
    }
  }

  return {
    stronglyConnectedComponents: components,
    directedAcyclic: !hasCycle,
  };
}

export async function graphBundle(
  root: string | URL,
  options: LoadOptions = {},
): Promise<GraphReport> {
  const bundle = await loadBundle(root, options);
  const nodes = graphNodes(bundle);
  const edges = graphEdges(bundle);
  const { stronglyConnectedComponents, directedAcyclic } = analyzeDirectedGraph(nodes, edges);
  return Object.freeze({
    root: bundle.root,
    nodes: nodes.length,
    edges: edges.length,
    weakly_connected_components: weakComponentCount(nodes, edges),
    strongly_connected_components: stronglyConnectedComponents,
    directed_acyclic: directedAcyclic,
  });
}
