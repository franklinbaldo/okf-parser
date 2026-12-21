import { OkfParserError } from "./core.js";
import { callRustProtocol, requireRustCore } from "./rust-core.js";
import {
  RustCoreError,
  expectArray,
  expectBoolean,
  expectNonNegativeInt,
  expectObject,
  expectSingleKey,
  expectString,
  expectStringArray,
  resolveRoot,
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
  options.signal?.throwIfAborted();
  if (documents.length === 0) {
    if (options.rustCore !== undefined) {
      requireRustCore({ explicit: options.rustCore });
    }
    return Object.freeze([]);
  }
  const result = await callRustProtocol("__format-text", { documents }, protocolOptions(options));
  const items = expectArray(result.documents, "documents");
  if (items.length !== documents.length) {
    throw new RustCoreError(
      `__format-text returned ${items.length} results for ${documents.length} documents`,
    );
  }
  return Object.freeze(
    items.map((entry, index): FormatTextOutcome => {
      const label = `documents[${index}]`;
      const item = expectObject(entry, label);
      const variant = expectSingleKey(item, ["text", "error"] as const, label);
      if (variant === "error") {
        return Object.freeze({
          kind: "skipped",
          error: expectString(item.error, `${label}.error`),
        });
      }
      return Object.freeze({
        kind: "formatted",
        text: expectString(item.text, `${label}.text`),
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
    throw new RustCoreError("__format-text returned an empty response");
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
  const root = resolveRoot(rootInput);
  const requestedWrite = options.write ?? false;
  const result = await callRustProtocol(
    "__format",
    {
      path: root,
      exclude: [...(options.exclude ?? [])],
      write: requestedWrite,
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

  if (written !== requestedWrite) {
    throw new RustCoreError(
      `format report written (${written}) does not match requested write (${requestedWrite})`,
    );
  }
  if (changedPaths.length + skipped.length > markdownCount) {
    throw new RustCoreError(
      `format report changed_paths (${changedPaths.length}) + skipped (${skipped.length}) exceeds markdown_count (${markdownCount})`,
    );
  }
  const expectedClean = changedPaths.length === 0 && skipped.length === 0;
  if (clean !== expectedClean) {
    throw new RustCoreError(
      `format report clean (${clean}) contradicts changed_paths/skipped`,
    );
  }
  const expectedSucceeded = skipped.length === 0 && (written || changedPaths.length === 0);
  if (succeeded !== expectedSucceeded) {
    throw new RustCoreError(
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
