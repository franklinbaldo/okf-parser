import { readFile, stat } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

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

const BATCH_SIZE = 256;
const utf8Decoder = new TextDecoder("utf-8", { fatal: true });

export type IngestionCapability = "identity" | "body" | "frontmatter" | "markdown_facts" | "digests";

const VALID_CAPABILITIES = new Set<string>([
  "identity",
  "body",
  "frontmatter",
  "markdown_facts",
  "digests",
]);

export interface DocumentEnvelope {
  readonly ordinal: number;
  readonly path: string;
  readonly size: number | null;
  readonly classification: string;
  readonly body?: string;
  readonly frontmatter?: Readonly<Record<string, FrontmatterValue>> | null;
  readonly facts?: MarkdownFacts;
  readonly sourceDigest?: string;
  readonly parsedDigest?: string | null;
  readonly error?: string;
}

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

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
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
      if (filePath === undefined) continue;
      let byteLength: number | null = null;
      try {
        const buffer = await readFile(filePath);
        byteLength = buffer.byteLength;
        const text = utf8Decoder.decode(buffer);
        results[index] = { ok: true, filePath, byteLength, text };
      } catch (error) {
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
): string {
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
  const root = path.resolve(rootInput instanceof URL ? fileURLToPath(rootInput) : rootInput);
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
    for (const [ordinal, filePath] of paths.entries()) {
      options.signal?.throwIfAborted();
      const relative = path.relative(root, filePath).split(path.sep).join("/");
      let size: number | null = null;
      let error: string | undefined;
      try {
        size = (await stat(filePath)).size;
      } catch (reason) {
        error = messageOf(reason);
      }
      const classification =
        error !== undefined
          ? "invalid"
          : isReservedDocument(filePath)
            ? "reserved"
            : "candidate";
      yield Object.freeze({
        ordinal,
        path: relative,
        size,
        classification,
        ...(error === undefined ? {} : { error }),
      });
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
      if (outcome === undefined) continue;
      const relative = path.relative(root, outcome.filePath).split(path.sep).join("/");
      if (!outcome.ok) {
        resolved.set(
          ordinal,
          Object.freeze({
            ordinal,
            path: relative,
            size: outcome.byteLength,
            classification: "invalid",
            error: messageOf(outcome.error),
          }),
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
    const stagedParsed: StagedParsed[] = [];
    for (let index = 0; index < stagedReads.length; index += 1) {
      const item = stagedReads[index];
      const parsed = parsedItems[index];
      if (item === undefined || parsed === undefined) continue;
      if (parsed instanceof DocumentParseError) {
        resolved.set(
          item.ordinal,
          Object.freeze({
            ordinal: item.ordinal,
            path: item.relative,
            size: item.byteLength,
            classification: "invalid",
            error: messageOf(parsed),
          }),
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
      for (let index = 0; index < stagedParsed.length; index += 1) {
        const item = stagedParsed[index];
        const facts = factsList[index];
        if (item !== undefined && facts !== undefined) {
          factsByOrdinal.set(item.ordinal, facts);
        }
      }
    }

    for (const item of stagedParsed) {
      const facts = factsByOrdinal.get(item.ordinal);
      resolved.set(
        item.ordinal,
        Object.freeze({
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
      const envelope = resolved.get(start + offset);
      if (envelope !== undefined) yield envelope;
    }
  }
}
