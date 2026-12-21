import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";

import { afterEach, expect, test } from "vitest";

import {
  OkfParserError,
  checkBundle,
  discoverMarkdown,
  graphBundle,
  inventoryBundle,
  loadBundle,
  renderDocuments,
} from "../src/index.js";
import { ensureTestRustCore } from "./test-env.js";

ensureTestRustCore();

const tempDirs: string[] = [];

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await mkdtemp(path.join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

afterEach(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir !== undefined) await rm(dir, { recursive: true, force: true });
  }
});

async function bundle(): Promise<string> {
  const root = await makeTempDir("okf-parser-ts-");
  await writeFile(path.join(root, "index.md"), "---\nokf_version: 0.2\n---\n# Knowledge\n");
  await writeFile(
    path.join(root, "one.md"),
    "---\ntype: Reference\ntitle: One\nrelated: two.md\n---\n# One\n[Two](two.md)\n",
  );
  await writeFile(path.join(root, "two.md"), "---\ntype: Reference\ntitle: Two\n---\n# Two\n");
  return root;
}

test("an absent .okfignore is the ordinary unfiltered case", async () => {
  const root = await bundle();
  await expect(discoverMarkdown(root)).resolves.toHaveLength(3);
});

test("validates, inventories with digests, and projects the graph", async () => {
  const root = await bundle();
  const report = await checkBundle(root);
  expect(report).toMatchObject({
    conformant: true,
    markdown_count: 3,
    concept_count: 2,
    reserved_count: 1,
    diagnostics: [],
  });
  const inventory = await inventoryBundle(root, { digests: true });
  expect(inventory.types).toEqual([{ concept_type: "Reference", concept_count: 2 }]);
  expect(inventory.digests).toHaveLength(2);
  expect(inventory.digests?.map((item) => item.path)).toEqual(["one.md", "two.md"]);

  // `related: two.md` is producer metadata; only [Two](two.md) is a relation.
  expect(await graphBundle(root)).toMatchObject({
    nodes: 2,
    edges: 1,
    weakly_connected_components: 1,
    strongly_connected_components: 2,
    directed_acyclic: true,
  });
});

test("applies .okfignore, exclude patterns, requireSpec, and normativeSpec", async () => {
  const root = await makeTempDir("okf-parser-ts-spec-");
  await mkdir(path.join(root, "vendor/knowledge"), { recursive: true });
  await writeFile(path.join(root, ".okfignore"), "vendor\n!vendor/knowledge\n");
  await writeFile(path.join(root, "vendor/ignored.md"), "---\ntype: Ignored\n---\n");
  await writeFile(path.join(root, "vendor/knowledge/kept.md"), "---\ntype: Note\n---\n");
  await writeFile(path.join(root, "extra.md"), "---\ntype: Skipped\n---\n");

  const paths = await discoverMarkdown(root, { exclude: ["extra.md"] });
  expect(paths.map((p) => path.relative(root, p))).toEqual(["vendor/knowledge/kept.md"]);

  const advisory = await checkBundle(root, {
    exclude: ["extra.md"],
    requireSpec: "specs/{slug}.md",
  });
  expect(advisory.conformant).toBe(true);
  expect(advisory.diagnostics).toMatchObject([{ code: "OKF010", severity: "warning" }]);

  const normative = await checkBundle(root, {
    exclude: ["extra.md"],
    requireSpec: "specs/{slug}.md",
    normativeSpec: true,
  });
  expect(normative.conformant).toBe(false);
  expect(normative.diagnostics).toMatchObject([{ code: "OKF010", severity: "error" }]);

  await expect(checkBundle(root, { normativeSpec: true })).rejects.toMatchObject({
    code: "OKF_CHECK_OPTIONS",
  });
});

test("bounded read-ahead preserves path order, isolates decode failures, and validates concurrency", async () => {
  const root = await makeTempDir("okf-parser-ts-read-ahead-");
  const names = Array.from({ length: 70 }, (_, index) => `concept-${String(index).padStart(3, "0")}.md`);
  await Promise.all(
    names.map((name) => writeFile(path.join(root, name), "---\ntype: Benchmark\n---\n# Concept\n")),
  );
  await writeFile(path.join(root, "invalid.md"), Buffer.from([0xff]));

  const sequential = await loadBundle(root, { readConcurrency: 1 });
  const loaded = await loadBundle(root, { readConcurrency: 32 });

  expect(loaded.concepts.map((concept) => concept.path)).toEqual(names);
  expect(loaded.diagnostics).toMatchObject([
    { code: "OKF001", path: "invalid.md", severity: "error" },
  ]);
  expect(loaded).toEqual(sequential);
  await expect(loadBundle(root, { readConcurrency: 0 })).rejects.toBeInstanceOf(OkfParserError);
  await expect(loadBundle(root, { readConcurrency: 0 })).rejects.toMatchObject({
    code: "OKF_READ_CONCURRENCY",
  });
});

test("graphBundle reports cycles and connected components accurately", async () => {
  const root = await makeTempDir("okf-parser-ts-cycle-");
  await writeFile(path.join(root, "a.md"), "---\ntype: Node\n---\n[B](b.md)\n");
  await writeFile(path.join(root, "b.md"), "---\ntype: Node\n---\n[A](a.md)\n");
  await writeFile(path.join(root, "c.md"), "---\ntype: Node\n---\nStandalone\n");

  const summary = await graphBundle(root);
  expect(summary).toMatchObject({
    nodes: 3,
    edges: 2,
    weakly_connected_components: 2,
    strongly_connected_components: 2,
    directed_acyclic: false,
  });
});

test("renderDocuments renders canonical OKF markdown through Rust", async () => {
  const rendered = await renderDocuments([
    { frontmatter: { type: "Note", title: "Hello" }, body: "# Hello\n" },
  ]);
  expect(rendered).toEqual(["---\ntype: Note\ntitle: Hello\n---\n# Hello\n"]);
});
