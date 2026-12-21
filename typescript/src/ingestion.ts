import { readFile, stat } from "node:fs/promises";
import path from "node:path";

import {
  DocumentParseError,
  OkfParserError,
  discoverMarkdown,
  isReservedDocument,
  parseTexts,
  validateReadConcurrency,
} from "./core.js";
import type { FrontmatterValue, LoadOptions, MarkdownFacts, ParsedTextResult } from "./core.js";
import { requireRustCore, rustMarkdownFactsBatch } from "./rust-core.js";
import { RustCoreError, resolveRoot } from "./wire.js";

const BATCH_SIZE = 256;
const utf8Decoder = new TextDecoder("utf-8", { fatal: true });

export type IngestionCapability = "identity" | "body" | "frontmatter" | "markdown_facts" | "digests";

export type DocumentClassification =
  | "invalid"
  | "reserved"
  | "candidate"
  | "untyped"
  | `typed:${string}`;

const VALID_CAPABILITIES = new Set<string>([
  "identity",
  "body",
  "frontmatter",
  "markdown_facts",
  "digests",
]);

export interface InvalidDocumentEnvelope {
  readonly ordinal: number;
  readonly path: string;
  readonly size: number | null;
  readonly classification: "invalid";
  readonly error: string;
  readonly body?: undefined;
  readonly frontmatter?: undefined;
  readonly facts?: undefined;
  readonly sourceDigest?: undefined;
  readonly parsedDigest?: undefined;
}

export interface ValidDocumentEnvelope {
  readonly ordinal: number;
  readonly path: string;
  readonly size: number;
  readonly classification: Exclude<DocumentClassification, "invalid">;
  readonly body?: string;
  readonly frontmatter?: Readonly<Record<string, FrontmatterValue>> | null;
  readonly facts?: MarkdownFacts;
  readonly sourceDigest?: string;
  readonly parsedDigest?: string | null;
  readonly error?: undefined;
}

export type DocumentEnvelope = InvalidDocumentEnvelope | ValidDocumentEnvelope;

export interface IngestionOptions extends LoadOptions {
  readonly capabilities?: readonly IngestionCapability[];
}

interface StagedRead {
  readonly ordinal: number;
  readonly filePath: string;
  readonly relative: string;
  readonly byteLength: number;
  readonly text: string;
}

interface StagedParsed {
  readonly ordinal: number;
  readonly filePath: string;
  readonly relative: string;
  readonly byteLength: number;
  readonly parsed: ParsedTextResult;
}

type ReadOutcome =
  | { readonly ok: true; readonly filePath: string; readonly byteLength: number; readonly text: string }
  | { readonly ok: false; readonly filePath: string; readonly byteLength: number | null; readonly error: unknown };

type StatOutcome =
  | { readonly ok: true; readonly filePath: string; readonly size: number }
  | { readonly ok: false; readonly filePath: string; readonly error: unknown };

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function makeInvalidEnvelope(
  ordinal: number,
  relative: string,
  size: number | null,
  error: unknown,
): InvalidDocumentEnvelope {
  if (!Number.isSafeInteger(ordinal) || ordinal < 0) {
    throw new RustCoreError(`invalid DocumentEnvelope ordinal: ${String(ordinal)}`);
  }
  if (size !== null && (!Number.isSafeInteger(size) || size < 0)) {
    throw new RustCoreError(`invalid DocumentEnvelope size: ${String(size)}`);
  }
  const message = messageOf(error);
  if (message === "") {
    throw new RustCoreError("invalid DocumentEnvelope requires a non-empty error message");
  }
  return Object.freeze({
    ordinal,
    path: relative,
    size,
    classification: "invalid",
    error: message,
  });
}

function makeValidEnvelope(envelope: ValidDocumentEnvelope): ValidDocumentEnvelope {
  if (!Number.isSafeInteger(envelope.ordinal) || envelope.ordinal < 0) {
    throw new RustCoreError(`invalid DocumentEnvelope ordinal: ${String(envelope.ordinal)}`);
  }
  if (!Number.isSafeInteger(envelope.size) || envelope.size < 0) {
    throw new RustCoreError(`invalid DocumentEnvelope size: ${String(envelope.size)}`);
  }
  if ((envelope.sourceDigest !== undefined) !== (envelope.parsedDigest !== undefined)) {
    throw new RustCoreError(
      "DocumentEnvelope sourceDigest and parsedDigest must both be present or both be omitted",
    );
  }
  return Object.freeze(envelope);
}

async function statBounded(
  filePaths: readonly string[],
  concurrency: number,
  signal?: AbortSignal,
): Promise<StatOutcome[]> {
  const results = new Array<StatOutcome>(filePaths.length);
  let next = 0;

  async function worker(): Promise<void> {
    while (next < filePaths.length) {
      signal?.throwIfAborted();
      const index = next;
      next += 1;
      const filePath = filePaths[index];
      if (filePath === undefined) {
        throw new RustCoreError(`missing path at batch index ${index}`);
      }
      try {
        const size = (await stat(filePath)).size;
        signal?.throwIfAborted();
        results[index] = { ok: true, filePath, size };
      } catch (error) {
        if (signal?.aborted) signal.throwIfAborted();
        results[index] = { ok: false, filePath, error };
      }
    }
  }

  const workers = Array.from({ length: Math.min(concurrency, filePaths.length) }, () => worker());
  await Promise.all(workers);
  return results;
}

async function readBounded(
  filePaths: readonly string[],
  concurrency: number,
  signal?: AbortSignal,
): Promise<ReadOutcome[]> {
  const results = new Array<ReadOutcome>(filePaths.length);
  let next = 0;

  async function worker(): Promise<void> {
    while (next < filePaths.length) {
      signal?.throwIfAborted();
      const index = next;
      next += 1;
      const filePath = filePaths[index];
      if (filePath === undefined) {
        throw new RustCoreError(`missing path at batch index ${index}`);
      }
      let byteLength: number | null = null;
      try {
        const buffer = await readFile(filePath, signal === undefined ? undefined : { signal });
        signal?.throwIfAborted();
        byteLength = buffer.byteLength;
        const text = utf8Decoder.decode(buffer);
        results[index] = { ok: true, filePath, byteLength, text };
      } catch (error) {
        if (signal?.aborted) signal.throwIfAborted();
        results[index] = { ok: false, filePath, byteLength, error };
      }
    }
  }

  const workers = Array.from({ length: Math.min(concurrency, filePaths.length) }, () => worker());
  await Promise.all(workers);
  return results;
}

function classify(
  filePath: string,
  frontmatter: Readonly<Record<string, FrontmatterValue>> | null,
): Exclude<DocumentClassification, "invalid" | "candidate"> {
  if (isReservedDocument(filePath)) return "reserved";
  if (frontmatter === null) return "untyped";
  const rawType = Object.hasOwn(frontmatter, "type") ? frontmatter.type : undefined;
  const conceptType = typeof rawType === "string" ? rawType.trim() : "";
  return conceptType !== "" ? `typed:${conceptType}` : "untyped";
}

export async function* ingestDocuments(
  rootInput: string | URL,
  options: IngestionOptions = {},
): AsyncGenerator<DocumentEnvelope> {
  const concurrency = validateReadConcurrency(options.readConcurrency);
  const requestedCapabilities = options.capabilities ?? ["identity"];
  for (const capability of requestedCapabilities) {
    if (!VALID_CAPABILITIES.has(capability)) {
      throw new OkfParserError(
        "OKF_INGESTION_CAPABILITY",
        `unsupported ingestion capability: ${String(capability)}`,
      );
    }
  }
  const root = resolveRoot(rootInput);
  const requested = new Set<IngestionCapability>(requestedCapabilities);
  requested.add("identity");
  const executable = requireRustCore(
    options.rustCore === undefined ? {} : { explicit: options.rustCore },
  );
  const paths = await discoverMarkdown(rootInput, {
    ...(options.exclude === undefined ? {} : { exclude: options.exclude }),
    rustCore: executable,
    ...(options.signal === undefined ? {} : { signal: options.signal }),
  });

  if (requested.size === 1) {
    for (let start = 0; start < paths.length; start += BATCH_SIZE) {
      const batchPaths = paths.slice(start, start + BATCH_SIZE);
      const stats = await statBounded(batchPaths, concurrency, options.signal);
      for (let offset = 0; offset < stats.length; offset += 1) {
        options.signal?.throwIfAborted();
        const ordinal = start + offset;
        const outcome = stats[offset];
        if (outcome === undefined) {
          throw new RustCoreError(`missing stat outcome for ordinal ${ordinal}`);
        }
        const relative = path.relative(root, outcome.filePath).split(path.sep).join("/");
        if (!outcome.ok) {
          yield makeInvalidEnvelope(ordinal, relative, null, outcome.error);
        } else {
          yield makeValidEnvelope({
            ordinal,
            path: relative,
            size: outcome.size,
            classification: isReservedDocument(outcome.filePath) ? "reserved" : "candidate",
          });
        }
      }
    }
    return;
  }

  for (let start = 0; start < paths.length; start += BATCH_SIZE) {
    const batchPaths = paths.slice(start, start + BATCH_SIZE);
    const resolved = new Map<number, DocumentEnvelope>();
    const reads = await readBounded(batchPaths, concurrency, options.signal);
    const stagedReads: StagedRead[] = [];

    for (let offset = 0; offset < reads.length; offset += 1) {
      const ordinal = start + offset;
      const outcome = reads[offset];
      if (outcome === undefined) {
        throw new RustCoreError(`missing read outcome for ordinal ${ordinal}`);
      }
      const relative = path.relative(root, outcome.filePath).split(path.sep).join("/");
      if (!outcome.ok) {
        resolved.set(
          ordinal,
          makeInvalidEnvelope(ordinal, relative, outcome.byteLength, outcome.error),
        );
        continue;
      }
      stagedReads.push({
        ordinal,
        filePath: outcome.filePath,
        relative,
        byteLength: outcome.byteLength,
        text: outcome.text,
      });
    }

    const parsedItems =
      stagedReads.length === 0
        ? []
        : await parseTexts(
            stagedReads.map((item) => ({ text: item.text, optional: true })),
            {
              rustCore: executable,
              ...(options.signal === undefined ? {} : { signal: options.signal }),
            },
          );
    if (parsedItems.length !== stagedReads.length) {
      throw new RustCoreError(
        `__parse returned ${parsedItems.length} results for ${stagedReads.length} staged documents`,
      );
    }
    const stagedParsed: StagedParsed[] = [];
    for (let index = 0; index < stagedReads.length; index += 1) {
      const item = stagedReads[index];
      const parsed = parsedItems[index];
      if (item === undefined || parsed === undefined) {
        throw new RustCoreError(`missing staged parse result at index ${index}`);
      }
      if (parsed instanceof DocumentParseError) {
        resolved.set(
          item.ordinal,
          makeInvalidEnvelope(item.ordinal, item.relative, item.byteLength, parsed),
        );
        continue;
      }
      stagedParsed.push({
        ordinal: item.ordinal,
        filePath: item.filePath,
        relative: item.relative,
        byteLength: item.byteLength,
        parsed,
      });
    }

    const factsByOrdinal = new Map<number, MarkdownFacts>();
    if (requested.has("markdown_facts") && stagedParsed.length > 0) {
      const factsList = await rustMarkdownFactsBatch(
        stagedParsed.map((item) => item.parsed.body),
        executable,
        options.signal,
      );
      if (factsList.length !== stagedParsed.length) {
        throw new RustCoreError(
          `__engine-facts returned ${factsList.length} results for ${stagedParsed.length} documents`,
        );
      }
      for (let index = 0; index < stagedParsed.length; index += 1) {
        const item = stagedParsed[index];
        const facts = factsList[index];
        if (item === undefined || facts === undefined) {
          throw new RustCoreError(`missing markdown facts result at index ${index}`);
        }
        factsByOrdinal.set(item.ordinal, facts);
      }
    }

    for (const item of stagedParsed) {
      const facts = factsByOrdinal.get(item.ordinal);
      if (requested.has("markdown_facts") && facts === undefined) {
        throw new RustCoreError(`missing markdown facts for ordinal ${item.ordinal}`);
      }
      resolved.set(
        item.ordinal,
        makeValidEnvelope({
          ordinal: item.ordinal,
          path: item.relative,
          size: item.byteLength,
          classification: classify(item.filePath, item.parsed.frontmatter),
          ...(requested.has("body") ? { body: item.parsed.body } : {}),
          ...(requested.has("frontmatter") ? { frontmatter: item.parsed.frontmatter } : {}),
          ...(facts === undefined ? {} : { facts }),
          ...(requested.has("digests")
            ? {
                sourceDigest: item.parsed.sourceDigest,
                parsedDigest: item.parsed.parsedDigest,
              }
            : {}),
        }),
      );
    }

    for (let offset = 0; offset < batchPaths.length; offset += 1) {
      options.signal?.throwIfAborted();
      const ordinal = start + offset;
      const envelope = resolved.get(ordinal);
      if (envelope === undefined) {
        throw new RustCoreError(`missing ingestion envelope for ordinal ${ordinal}`);
      }
      yield envelope;
    }
  }
}
