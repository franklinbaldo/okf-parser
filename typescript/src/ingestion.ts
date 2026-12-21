import path from "node:path";
import { stat } from "node:fs/promises";
import { fileURLToPath } from "node:url";

import {
  OkfParserError,
  discoverMarkdown,
  isReservedDocument,
  markdownFacts,
  normalizeConceptType,
  readUtf8Ordered,
  splitOptionalFrontmatter,
  validateReadConcurrency,
} from "./core.js";
import type { FrontmatterValue, LoadOptions, MarkdownFacts } from "./core.js";
import { parsedDigest, sourceDigest } from "./digests.js";

export type IngestionCapability = "identity" | "body" | "frontmatter" | "markdown_facts" | "digests";

const VALID_CAPABILITIES = new Set<string>([
  "identity",
  "body",
  "frontmatter",
  "markdown_facts",
  "digests",
]);

type DocumentClassification =
  | { readonly kind: "reserved" }
  | { readonly kind: "candidate" }
  | { readonly kind: "typed"; readonly conceptType: string }
  | { readonly kind: "untyped" }
  | { readonly kind: "invalid" };

function formatClassification(classification: DocumentClassification): string {
  switch (classification.kind) {
    case "reserved":
      return "reserved";
    case "candidate":
      return "candidate";
    case "typed":
      return `typed:${classification.conceptType}`;
    case "untyped":
      return "untyped";
    case "invalid":
      return "invalid";
  }
}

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

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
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
  const paths = await discoverMarkdown(rootInput, options);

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
      const classification: DocumentClassification =
        error !== undefined
          ? { kind: "invalid" }
          : isReservedDocument(filePath)
            ? { kind: "reserved" }
            : { kind: "candidate" };
      yield Object.freeze({
        ordinal,
        path: relative,
        size,
        classification: formatClassification(classification),
        ...(error === undefined ? {} : { error }),
      });
    }
    return;
  }

  let ordinal = 0;
  for await (const loaded of readUtf8Ordered(paths, concurrency, options.signal)) {
    const relative = path.relative(root, loaded.filePath).split(path.sep).join("/");
    if (!loaded.ok) {
      yield Object.freeze({
        ordinal: ordinal++,
        path: relative,
        size: loaded.byteLength,
        classification: formatClassification({ kind: "invalid" }),
        error: messageOf(loaded.error),
      });
      continue;
    }
    try {
      const [frontmatter, body] = splitOptionalFrontmatter(loaded.text);
      const reserved = isReservedDocument(loaded.filePath);
      const conceptType = normalizeConceptType(frontmatter?.type);
      const classification: DocumentClassification = reserved
        ? { kind: "reserved" }
        : conceptType !== ""
          ? { kind: "typed", conceptType }
          : { kind: "untyped" };
      yield Object.freeze({
        ordinal: ordinal++,
        path: relative,
        size: loaded.byteLength,
        classification: formatClassification(classification),
        ...(requested.has("body") ? { body } : {}),
        ...(requested.has("frontmatter") ? { frontmatter } : {}),
        ...(requested.has("markdown_facts") ? { facts: markdownFacts(body) } : {}),
        ...(requested.has("digests")
          ? {
              sourceDigest: sourceDigest(loaded.text),
              parsedDigest: frontmatter === null ? null : parsedDigest(frontmatter, body),
            }
          : {}),
      });
    } catch (error) {
      yield Object.freeze({
        ordinal: ordinal++,
        path: relative,
        size: loaded.byteLength,
        classification: formatClassification({ kind: "invalid" }),
        error: messageOf(error),
      });
    }
  }
}
