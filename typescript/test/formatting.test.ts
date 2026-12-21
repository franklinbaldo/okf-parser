import { mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";

import { expect, test } from "vitest";

import { formatMarkdown, formatPath } from "../src/formatting.js";
import { ensureTestRustCore } from "./test-env.js";

ensureTestRustCore();

interface FormattingCase {
  readonly name: string;
  readonly source: string;
  readonly expect_change: boolean | null;
  readonly required: readonly string[];
  readonly forbidden: readonly string[];
}

const cases = JSON.parse(
  await readFile(new URL("../../conformance/formatting.json", import.meta.url), "utf8"),
) as readonly FormattingCase[];

test.each(cases)("shared formatting contract: $name", async (item) => {
  const formatted = await formatMarkdown(item.source);
  expect(await formatMarkdown(formatted)).toBe(formatted);
  if (item.expect_change !== null) expect(formatted !== item.source).toBe(item.expect_change);
  for (const required of item.required) expect(formatted).toContain(required);
  for (const forbidden of item.forbidden) expect(formatted).not.toContain(forbidden);
});

test("formatPath writes canonical simple frontmatter order", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-parser-format-frontmatter-"));
  const markdownPath = path.join(root, "concept.md");
  await writeFile(
    markdownPath,
    "---\nstatus: active\ndescription: Plain text\ntype: Reference\nnumber: 0012\ntitle: Example\nactive: false\n---\n# Example\n",
    "utf8",
  );

  const report = await formatPath(root, { write: true });
  const written = await readFile(markdownPath, "utf8");

  expect(report.succeeded).toBe(true);
  expect(
    written.startsWith(
      "---\ntype: Reference\ntitle: Example\ndescription: Plain text\nactive: false\nnumber: 0012\nstatus: active\n---\n",
    ),
  ).toBe(true);
});

test("check is read-only and write is explicit", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-parser-format-"));
  const markdownPath = path.join(root, "concept.md");
  const original = "# Heading\n\n-   item\n";
  await writeFile(markdownPath, original, "utf8");

  const check = await formatPath(root);
  expect(check).toMatchObject({
    markdown_count: 1,
    changed_paths: ["concept.md"],
    skipped: [],
    written: false,
    clean: false,
    succeeded: false,
  });
  expect(await readFile(markdownPath, "utf8")).toBe(original);

  const write = await formatPath(root, { write: true });
  expect(write.written).toBe(true);
  expect(write.succeeded).toBe(true);
  expect(await readFile(markdownPath, "utf8")).toBe("# Heading\n\n- item\n");
});

test("unreadable UTF-8 is skipped and prevents success", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-parser-format-"));
  await writeFile(path.join(root, "latin1.md"), Buffer.from([0x23, 0x20, 0x43, 0x61, 0x66, 0xe9]));

  const report = await formatPath(root, { write: true });
  expect(report).toMatchObject({
    markdown_count: 1,
    changed_paths: [],
    written: true,
    clean: false,
    succeeded: false,
  });
  expect(report.skipped.map((entry) => entry.path)).toEqual(["latin1.md"]);
});

test("rejects hybrid __format-text items and contradictory formatPath written flag", async () => {
  const { rm } = await import("node:fs/promises");
  const { RustCoreError, formatMarkdownBatch } = await import("../src/index.js");
  const root = await mkdtemp(path.join(tmpdir(), "okf-parser-format-proto-"));
  try {
    const hybrid = path.join(root, "hybrid.sh");
    await writeFile(
      hybrid,
      '#!/bin/sh\necho \'{"protocol":1,"result":{"documents":[{"text":"ok","error":"bad"}]}}\'\n',
      { mode: 0o755 },
    );
    await expect(formatMarkdownBatch(["# ok"], { rustCore: hybrid })).rejects.toBeInstanceOf(
      RustCoreError,
    );

    const wrongWritten = path.join(root, "wrong-written.sh");
    await writeFile(
      wrongWritten,
      '#!/bin/sh\necho \'{"protocol":1,"result":{"markdown_count":1,"clean":true,"changed_paths":[],"skipped":[],"succeeded":true,"written":true}}\'\n',
      { mode: 0o755 },
    );
    await expect(formatPath(root, { write: false, rustCore: wrongWritten })).rejects.toBeInstanceOf(
      RustCoreError,
    );
    await expect(
      formatMarkdownBatch([], { signal: AbortSignal.abort(new Error("cancelled")) }),
    ).rejects.toThrow("cancelled");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
