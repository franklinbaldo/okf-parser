import path from "node:path";
import { fileURLToPath } from "node:url";

import { OkfParserError } from "./core.js";
import { callRustProtocol } from "./rust-core.js";
import {
  expectArray,
  expectBoolean,
  expectNonNegativeInt,
  expectObject,
  expectString,
  expectStringArray,
} from "./wire.js";

export interface FormatOptions {
  readonly exclude?: readonly string[];
  readonly write?: boolean;
  readonly rustCore?: string;
  readonly signal?: AbortSignal;
}

export interface SkippedDocument {
  readonly path: string;
  readonly reason: string;
}

export interface FormatReport {
  readonly markdown_count: number;
  readonly clean: boolean;
  readonly changed_paths: readonly string[];
  readonly skipped: readonly SkippedDocument[];
  readonly succeeded: boolean;
  readonly written: boolean;
}

export type FormatTextOutcome =
  | { readonly kind: "formatted"; readonly text: string }
  | { readonly kind: "skipped"; readonly error: string };

function protocolOptions(options: { readonly rustCore?: string; readonly signal?: AbortSignal }) {
  return {
    ...(options.rustCore === undefined ? {} : { rustCore: options.rustCore }),
    ...(options.signal === undefined ? {} : { signal: options.signal }),
  };
}

export async function formatMarkdownBatch(
  documents: readonly string[],
  options: { readonly rustCore?: string; readonly signal?: AbortSignal } = {},
): Promise<readonly FormatTextOutcome[]> {
  const result = await callRustProtocol("__format-text", { documents }, protocolOptions(options));
  const items = expectArray(result.documents, "documents");
  if (items.length !== documents.length) {
    throw new OkfParserError(
      "OKF_PROTOCOL",
      `__format-text returned ${items.length} results for ${documents.length} documents`,
    );
  }
  return Object.freeze(
    items.map((entry, index): FormatTextOutcome => {
      const item = expectObject(entry, `documents[${index}]`);
      if (Object.hasOwn(item, "error")) {
        return Object.freeze({
          kind: "skipped",
          error: expectString(item.error, `documents[${index}].error`),
        });
      }
      return Object.freeze({
        kind: "formatted",
        text: expectString(item.text, `documents[${index}].text`),
      });
    }),
  );
}

export async function formatMarkdown(
  text: string,
  options: { readonly rustCore?: string; readonly signal?: AbortSignal } = {},
): Promise<string> {
  const [outcome] = await formatMarkdownBatch([text], options);
  if (outcome === undefined) {
    throw new OkfParserError("OKF_PROTOCOL", "__format-text returned an empty response");
  }
  if (outcome.kind === "skipped") {
    throw new OkfParserError("OKF_FORMAT_SKIPPED", outcome.error);
  }
  return outcome.text;
}

export async function formatPath(
  rootInput: string | URL,
  options: FormatOptions = {},
): Promise<FormatReport> {
  const root = path.resolve(rootInput instanceof URL ? fileURLToPath(rootInput) : rootInput);
  const result = await callRustProtocol(
    "__format",
    {
      path: root,
      exclude: [...(options.exclude ?? [])],
      write: options.write ?? false,
    },
    protocolOptions(options),
  );
  const markdownCount = expectNonNegativeInt(result.markdown_count, "markdown_count");
  const clean = expectBoolean(result.clean, "clean");
  const changedPaths = expectStringArray(result.changed_paths, "changed_paths");
  const skipped = Object.freeze(
    expectArray(result.skipped, "skipped").map((entry, index) => {
      const item = expectObject(entry, `skipped[${index}]`);
      return Object.freeze({
        path: expectString(item.path, `skipped[${index}].path`),
        reason: expectString(item.reason, `skipped[${index}].reason`),
      });
    }),
  );
  const succeeded = expectBoolean(result.succeeded, "succeeded");
  const written = expectBoolean(result.written, "written");

  const expectedClean = changedPaths.length === 0 && skipped.length === 0;
  if (clean !== expectedClean) {
    throw new OkfParserError(
      "OKF_PROTOCOL",
      `format report clean (${clean}) contradicts changed_paths/skipped`,
    );
  }
  const expectedSucceeded = skipped.length === 0 && (written || changedPaths.length === 0);
  if (succeeded !== expectedSucceeded) {
    throw new OkfParserError(
      "OKF_PROTOCOL",
      `format report succeeded (${succeeded}) contradicts skipped/written/changed_paths`,
    );
  }

  return Object.freeze({
    markdown_count: markdownCount,
    clean,
    changed_paths: changedPaths,
    skipped,
    succeeded,
    written,
  });
}
