import { readFile, rename, unlink, writeFile } from "node:fs/promises";
import path from "node:path";
import { isDeepStrictEqual } from "node:util";
import { fileURLToPath } from "node:url";

import type { Node, Parent } from "unist";
import { frontmatterFromMarkdown, frontmatterToMarkdown } from "mdast-util-frontmatter";
import { fromMarkdown } from "mdast-util-from-markdown";
import { gfmFromMarkdown, gfmToMarkdown } from "mdast-util-gfm";
import { toMarkdown } from "mdast-util-to-markdown";
import { frontmatter } from "micromark-extension-frontmatter";
import { gfm } from "micromark-extension-gfm";

import { OkfParserError, discoverMarkdown, splitFrontmatterSource } from "./core.js";
import { normalizeNewlines } from "./digests.js";

const BLOCK_CONTAINERS = new Set([
  "root",
  "blockquote",
  "list",
  "listItem",
  "table",
  "tableRow",
  "tableCell",
  "footnoteDefinition",
]);
const PREFERRED_FRONTMATTER_KEYS = ["type", "title", "description"] as const;
const SIMPLE_KEY = /^[A-Za-z_][A-Za-z0-9_.-]*$/u;
const UNSAFE_VALUE_PREFIXES = new Set(["-", "?", ":", ",", "[", "]", "{", "}", "#", "&", "*", "!", "|", ">", "'", '"', "%", "@", "`"]);

export type ProtectedAttribute = string | number | boolean | null | readonly string[];

export type ProtectedBlockRecord =
  | {
      readonly type: "heading";
      readonly depth: number;
      readonly attributes: Readonly<{ readonly depth: number | null }>;
    }
  | {
      readonly type: "list";
      readonly depth: number;
      readonly attributes: Readonly<{
        readonly ordered: boolean | null;
        readonly start: number | null;
        readonly spread: boolean | null;
      }>;
    }
  | {
      readonly type: "listItem";
      readonly depth: number;
      readonly attributes: Readonly<{
        readonly spread: boolean | null;
        readonly checked: boolean | null;
      }>;
    }
  | {
      readonly type: "code";
      readonly depth: number;
      readonly attributes: Readonly<{
        readonly lang: string | null;
        readonly meta: string | null;
      }>;
      readonly content: string;
    }
  | {
      readonly type: "table";
      readonly depth: number;
      readonly attributes: Readonly<{ readonly align: readonly string[] }>;
    }
  | {
      readonly type: "definition";
      readonly depth: number;
      readonly attributes: Readonly<{
        readonly identifier: string | null;
        readonly label: string | null;
        readonly url: string | null;
        readonly title: string | null;
      }>;
    }
  | {
      readonly type: "footnoteDefinition";
      readonly depth: number;
      readonly attributes: Readonly<{ readonly identifier: string | null }>;
    }
  | {
      readonly type: "yaml" | "html";
      readonly depth: number;
      readonly attributes: Readonly<Record<string, never>>;
      readonly content: string;
    }
  | {
      readonly type: "blockquote" | "tableRow" | "tableCell" | "paragraph" | "thematicBreak";
      readonly depth: number;
      readonly attributes: Readonly<Record<string, never>>;
    };

export interface FormatOptions {
  readonly exclude?: readonly string[];
  readonly signal?: AbortSignal;
  readonly write?: boolean;
}

export interface FormatReport {
  readonly markdown_count: number;
  readonly changed_paths: readonly string[];
  readonly skipped_paths: readonly string[];
  readonly written: boolean;
  readonly clean: boolean;
  readonly succeeded: boolean;
}

type FileFormatOutcome =
  | { readonly kind: "unchanged"; readonly relative: string }
  | {
      readonly kind: "changed";
      readonly relative: string;
      readonly absolutePath: string;
      readonly originalBytes: Buffer;
      readonly formatted: string;
    }
  | { readonly kind: "skipped"; readonly relative: string };

function parseMarkdown(text: string) {
  return fromMarkdown(text, {
    extensions: [frontmatter(["yaml"]), gfm()],
    mdastExtensions: [frontmatterFromMarkdown(["yaml"]), gfmFromMarkdown()],
  });
}

function frontmatterKeyOrder(key: string): readonly [number, string] {
  const rank = PREFERRED_FRONTMATTER_KEYS.indexOf(
    key as (typeof PREFERRED_FRONTMATTER_KEYS)[number],
  );
  return rank >= 0 ? [rank, ""] : [PREFERRED_FRONTMATTER_KEYS.length, key];
}

function compareLexical(left: string, right: string): number {
  if (left < right) return -1;
  if (left > right) return 1;
  return 0;
}

function simpleFrontmatterLine(line: string): readonly [string, string] | null {
  const separator = line.indexOf(":");
  if (separator < 0) return null;
  const key = line.slice(0, separator);
  if (!SIMPLE_KEY.test(key)) return null;
  const remainder = line.slice(separator + 1);
  let value = "";
  if (remainder.length > 0) {
    if (!remainder.startsWith(" ") || remainder.startsWith("  ")) return null;
    value = remainder.slice(1);
  }
  if (
    value !== value.trim() ||
    value.includes("\t") ||
    value.includes("#") ||
    value.includes(": ") ||
    value.endsWith(":") ||
    (value.length > 0 && UNSAFE_VALUE_PREFIXES.has(value[0]!))
  ) {
    return null;
  }
  return [key, line];
}

export function canonicalizeSimpleFrontmatterBlock(block: string): string {
  if (block.length === 0) return block;
  const terminalNewline = block.endsWith("\n");
  const content = terminalNewline ? block.slice(0, -1) : block;
  if (content.length === 0) return block;

  const seen = new Set<string>();
  const rows: Array<readonly [string, string]> = [];
  for (const line of content.split("\n")) {
    const parsed = simpleFrontmatterLine(line);
    if (parsed === null || seen.has(parsed[0])) return block;
    seen.add(parsed[0]);
    rows.push(parsed);
  }
  rows.sort((left, right) => {
    const a = frontmatterKeyOrder(left[0]);
    const b = frontmatterKeyOrder(right[0]);
    return a[0] - b[0] || compareLexical(a[1], b[1]);
  });
  const ordered = rows.map((row) => row[1]).join("\n");
  return terminalNewline ? `${ordered}\n` : ordered;
}

function orderedSimpleFrontmatter(text: string): string {
  const split = splitFrontmatterSource(text);
  if (split.kind !== "present") return text;
  const normalizedYaml = normalizeNewlines(split.yaml);
  const ordered = canonicalizeSimpleFrontmatterBlock(normalizedYaml);
  if (ordered === normalizedYaml) return text;
  return ordered === ""
    ? `---\n---\n${split.body}`
    : `---\n${ordered}\n---\n${split.body}`;
}

function isParent(node: Node): node is Parent {
  return "children" in node && Array.isArray(node.children);
}

function recordOf(node: Node): Readonly<Record<string, unknown>> {
  return node as Node & Readonly<Record<string, unknown>>;
}

function nullableString(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

function nullableNumber(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

function nullableBoolean(value: unknown): boolean | null {
  return typeof value === "boolean" ? value : null;
}

function stringArray(value: unknown): readonly string[] {
  if (!Array.isArray(value)) return Object.freeze([]);
  return Object.freeze(value.map((item) => (typeof item === "string" ? item : "")));
}

function emptyAttributes(): Readonly<Record<string, never>> {
  return Object.freeze({});
}

function toProtectedBlockRecord(node: Node, depth: number): ProtectedBlockRecord | null {
  const record = recordOf(node);
  switch (node.type) {
    case "heading":
      return Object.freeze({
        type: "heading",
        depth,
        attributes: Object.freeze({ depth: nullableNumber(record.depth) }),
      });
    case "list":
      return Object.freeze({
        type: "list",
        depth,
        attributes: Object.freeze({
          ordered: nullableBoolean(record.ordered),
          start: nullableNumber(record.start),
          spread: nullableBoolean(record.spread),
        }),
      });
    case "listItem":
      return Object.freeze({
        type: "listItem",
        depth,
        attributes: Object.freeze({
          spread: nullableBoolean(record.spread),
          checked: nullableBoolean(record.checked),
        }),
      });
    case "code":
      return Object.freeze({
        type: "code",
        depth,
        attributes: Object.freeze({
          lang: nullableString(record.lang),
          meta: nullableString(record.meta),
        }),
        content: typeof record.value === "string" ? record.value : "",
      });
    case "table":
      return Object.freeze({
        type: "table",
        depth,
        attributes: Object.freeze({ align: stringArray(record.align) }),
      });
    case "definition":
      return Object.freeze({
        type: "definition",
        depth,
        attributes: Object.freeze({
          identifier: nullableString(record.identifier),
          label: nullableString(record.label),
          url: nullableString(record.url),
          title: nullableString(record.title),
        }),
      });
    case "footnoteDefinition":
      return Object.freeze({
        type: "footnoteDefinition",
        depth,
        attributes: Object.freeze({ identifier: nullableString(record.identifier) }),
      });
    case "yaml":
    case "html":
      return Object.freeze({
        type: node.type,
        depth,
        attributes: emptyAttributes(),
        content: typeof record.value === "string" ? record.value : "",
      });
    case "blockquote":
    case "tableRow":
    case "tableCell":
    case "paragraph":
    case "thematicBreak":
      return Object.freeze({
        type: node.type,
        depth,
        attributes: emptyAttributes(),
      });
    default:
      return null;
  }
}

function collectProtectedBlocks(
  node: Node,
  depth: number,
  output: ProtectedBlockRecord[],
): void {
  if (node.type !== "root") {
    const protectedRecord = toProtectedBlockRecord(node, depth);
    if (protectedRecord !== null) output.push(protectedRecord);
  }
  if (!BLOCK_CONTAINERS.has(node.type) || !isParent(node)) return;
  for (const child of node.children) collectProtectedBlocks(child, depth + 1, output);
}

export function protectedBlockSignature(text: string): readonly ProtectedBlockRecord[] {
  const output: ProtectedBlockRecord[] = [];
  collectProtectedBlocks(parseMarkdown(text), 0, output);
  return Object.freeze(output);
}

export function formatMarkdown(text: string): string {
  return toMarkdown(parseMarkdown(text), {
    extensions: [frontmatterToMarkdown(["yaml"]), gfmToMarkdown()],
    bullet: "-",
    bulletOther: "*",
    bulletOrdered: ".",
    emphasis: "*",
    fence: "`",
    fences: true,
    incrementListMarker: true,
    listItemIndent: "one",
    rule: "-",
  });
}

export function safeFormatMarkdown(text: string): string | null {
  const formatted = formatMarkdown(text);
  return isDeepStrictEqual(protectedBlockSignature(formatted), protectedBlockSignature(text))
    ? formatted
    : null;
}

function safeFormatPathText(text: string): string | null {
  const normalized = text.startsWith("\uFEFF") ? text.slice(1) : text;
  const ordered = orderedSimpleFrontmatter(normalized);
  const formatted = formatMarkdown(ordered);
  return isDeepStrictEqual(protectedBlockSignature(formatted), protectedBlockSignature(ordered))
    ? formatted
    : null;
}

async function readUtf8Bytes(filePath: string): Promise<readonly [Buffer, string]> {
  const bytes = await readFile(filePath);
  const text = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes);
  return [bytes, text];
}

export async function formatPath(
  input: string | URL,
  options: FormatOptions = {},
): Promise<FormatReport> {
  const root = path.resolve(input instanceof URL ? fileURLToPath(input) : input);
  const paths = await discoverMarkdown(root, {
    ...(options.exclude === undefined ? {} : { exclude: options.exclude }),
    ...(options.signal === undefined ? {} : { signal: options.signal }),
  });
  const outcomes: FileFormatOutcome[] = [];

  for (const markdownPath of paths) {
    options.signal?.throwIfAborted();
    const relative = path.relative(root, markdownPath).split(path.sep).join("/");
    let originalBytes: Buffer;
    let original: string;
    try {
      [originalBytes, original] = await readUtf8Bytes(markdownPath);
    } catch {
      options.signal?.throwIfAborted();
      outcomes.push({ kind: "skipped", relative });
      continue;
    }
    const formatted = safeFormatPathText(original);
    if (formatted === null) {
      outcomes.push({ kind: "skipped", relative });
      continue;
    }
    if (formatted === original) {
      outcomes.push({ kind: "unchanged", relative });
      continue;
    }
    outcomes.push({
      kind: "changed",
      relative,
      absolutePath: markdownPath,
      originalBytes,
      formatted,
    });
  }

  const changed = outcomes.filter(
    (outcome): outcome is Extract<FileFormatOutcome, { readonly kind: "changed" }> =>
      outcome.kind === "changed",
  );
  const skipped = outcomes.filter(
    (outcome): outcome is Extract<FileFormatOutcome, { readonly kind: "skipped" }> =>
      outcome.kind === "skipped",
  );

  const written = options.write === true;
  if (written && changed.length > 0) {
    for (const outcome of changed) {
      options.signal?.throwIfAborted();
      let current: Buffer;
      try {
        current = await readFile(outcome.absolutePath);
      } catch (error) {
        throw new OkfParserError(
          "OKF_FORMAT_CONFLICT",
          `cannot re-read ${outcome.relative} before formatting: ${
            error instanceof Error ? error.message : String(error)
          }`,
          { path: outcome.relative, cause: error },
        );
      }
      if (Buffer.compare(current, outcome.originalBytes) !== 0) {
        throw new OkfParserError(
          "OKF_FORMAT_CONFLICT",
          `file changed before formatting could write it: ${outcome.relative}`,
          { path: outcome.relative },
        );
      }
    }

    const applied: Array<Extract<FileFormatOutcome, { readonly kind: "changed" }>> = [];
    for (const [index, outcome] of changed.entries()) {
      const tempPath = `${outcome.absolutePath}.okf-tmp-${process.pid}-${index}`;
      try {
        options.signal?.throwIfAborted();
        await writeFile(tempPath, outcome.formatted, "utf8");
        await rename(tempPath, outcome.absolutePath);
        applied.push(outcome);
      } catch (error) {
        try {
          await unlink(tempPath);
        } catch {
          // Temp file may not exist or may already have been renamed.
        }
        for (const previous of applied.reverse()) {
          try {
            await writeFile(previous.absolutePath, previous.originalBytes);
          } catch {
            // Preserve the primary write/abort failure.
          }
        }
        throw error;
      }
    }
  }

  const changedPaths = changed.map((outcome) => outcome.relative);
  const skippedPaths = skipped.map((outcome) => outcome.relative);
  const clean = changedPaths.length === 0 && skippedPaths.length === 0;
  const succeeded = skippedPaths.length === 0 && (written || changedPaths.length === 0);
  return Object.freeze({
    markdown_count: paths.length,
    changed_paths: Object.freeze(changedPaths),
    skipped_paths: Object.freeze(skippedPaths),
    written,
    clean,
    succeeded,
  });
}
