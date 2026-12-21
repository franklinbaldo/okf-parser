import { mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";

import { expect, test } from "vitest";

import { ingestDocuments } from "../src/index.js";
import { ensureTestRustCore } from "./test-env.js";

ensureTestRustCore();

test("identity projection emits ordered envelopes without parsing content", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-ingestion-identity-"));
  await writeFile(path.join(root, "b.md"), "not frontmatter", "utf8");
  await writeFile(path.join(root, "a.md"), "also not frontmatter", "utf8");

  const envelopes = [];
  for await (const envelope of ingestDocuments(root)) envelopes.push(envelope);

  expect(envelopes.map((item) => item.path)).toEqual(["a.md", "b.md"]);
  expect(envelopes.map((item) => item.ordinal)).toEqual([0, 1]);
  expect(envelopes.every((item) => item.body === undefined)).toBe(true);
});

test("projects frontmatter and Markdown facts without retaining body", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-ingestion-facts-"));
  await writeFile(
    path.join(root, "one.md"),
    "---\ntype: Note\ntitle: One\n---\n# Heading\n\n[Two](two.md)\n",
    "utf8",
  );

  const envelopes = [];
  for await (const envelope of ingestDocuments(root, {
    capabilities: ["frontmatter", "markdown_facts"],
    readConcurrency: 1,
  })) {
    envelopes.push(envelope);
  }

  expect(envelopes[0]).toMatchObject({
    classification: "typed:Note",
    frontmatter: { type: "Note", title: "One" },
    facts: { links: ["two.md"], headings: [[1, "Heading"]] },
  });
  expect(envelopes[0]?.body).toBeUndefined();
});

test("digest capability composes with projection pushdown", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-ingest-digest-"));
  await writeFile(path.join(root, "note.md"), "\uFEFF---\r\ntype: Note\r\n---\r\nBody\r\n");
  const rows = [];
  for await (const row of ingestDocuments(root, { capabilities: ["digests"] })) rows.push(row);
  expect(rows).toHaveLength(1);
  expect(rows[0]?.sourceDigest).toMatch(/^sha256:[0-9a-f]{64}$/u);
  expect(rows[0]?.parsedDigest).toMatch(/^okf-parsed-v1-jcs-sha256:[0-9a-f]{64}$/u);
  expect(rows[0]?.body).toBeUndefined();
  expect(rows[0]?.frontmatter).toBeUndefined();
});

test("validates readConcurrency upfront in identity-only mode and trims conceptType like core", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-ingest-regression-"));
  await writeFile(path.join(root, "blank.md"), "---\ntype:   \n---\nBody\n");
  await writeFile(path.join(root, "trimmed.md"), "---\ntype:  Note \n---\nBody\n");

  const identityIterator = ingestDocuments(root, { readConcurrency: 0 });
  await expect(identityIterator.next()).rejects.toMatchObject({
    code: "OKF_READ_CONCURRENCY",
  });

  const rows = [];
  for await (const row of ingestDocuments(root, { capabilities: ["frontmatter"] })) {
    rows.push(row);
  }
  expect(rows.map((row) => [row.path, row.classification])).toEqual([
    ["blank.md", "untyped"],
    ["trimmed.md", "typed:Note"],
  ]);
});

test("rejects unknown capabilities and preserves byte size on invalid UTF-8", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-ingest-caps-"));
  const badBytes = Buffer.from([0xff, 0xfe, 0xfd]);
  await writeFile(path.join(root, "bad.md"), badBytes);

  await expect(
    ingestDocuments(root, { capabilities: ["unknown" as never] }).next(),
  ).rejects.toMatchObject({ code: "OKF_INGESTION_CAPABILITY" });

  const rows = [];
  for await (const row of ingestDocuments(root, { capabilities: ["frontmatter"] })) rows.push(row);
  expect(rows[0]).toMatchObject({
    path: "bad.md",
    classification: "invalid",
    size: badBytes.byteLength,
  });

  const controller = new AbortController();
  controller.abort(new Error("stop ingestion"));
  await expect(
    ingestDocuments(root, { capabilities: ["frontmatter"], signal: controller.signal }).next(),
  ).rejects.toThrow("stop ingestion");
});
