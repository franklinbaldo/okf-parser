import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";

import { afterEach, expect, test } from "vitest";

import {
  DocumentParseError,
  OkfParserError,
  RustCoreError,
  checkBundle,
  discoverMarkdown,
  graphBundle,
  inventoryBundle,
  loadBundle,
  parseDocument,
  parseTexts,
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

test("enforces concurrency cap, strict UTF-8 in parseDocument, and protocol invariants", async () => {
  const root = await makeTempDir("okf-parser-ts-invariants-");
  await expect(loadBundle(root, { readConcurrency: 257 })).rejects.toMatchObject({
    code: "OKF_READ_CONCURRENCY",
  });

  const invalidUtf8 = path.join(root, "bad.md");
  await writeFile(invalidUtf8, Buffer.from([0x2d, 0x2d, 0x2d, 0x0a, 0xff, 0xfe]));
  await expect(parseDocument(invalidUtf8)).rejects.toBeInstanceOf(DocumentParseError);

  const partialParse = path.join(root, "partial-parse.sh");
  await writeFile(
    partialParse,
    '#!/bin/sh\necho \'{"protocol":1,"result":{"documents":[{"frontmatter":{"type":"Note"},"frontmatter_json":null,"body":"","source_digest":"s","parsed_digest":null}]}}\'\n',
    { mode: 0o755 },
  );
  await expect(
    parseTexts([{ text: "---\ntype: Note\n---\n", optional: true }], { rustCore: partialParse }),
  ).rejects.toBeInstanceOf(RustCoreError);

  const hybridParse = path.join(root, "hybrid-parse.sh");
  await writeFile(
    hybridParse,
    '#!/bin/sh\necho \'{"protocol":1,"result":{"documents":[{"error":"boom","body":""}]}}\'\n',
    { mode: 0o755 },
  );
  await expect(
    parseTexts([{ text: "# x", optional: true }], { rustCore: hybridParse }),
  ).rejects.toBeInstanceOf(RustCoreError);

  const nullNonOptional = path.join(root, "null-non-optional.sh");
  await writeFile(
    nullNonOptional,
    '#!/bin/sh\necho \'{"protocol":1,"result":{"documents":[{"frontmatter":null,"frontmatter_json":null,"body":"","source_digest":"s","parsed_digest":null}]}}\'\n',
    { mode: 0o755 },
  );
  await expect(
    parseTexts([{ text: "# x", optional: false }], { rustCore: nullNonOptional }),
  ).rejects.toBeInstanceOf(RustCoreError);

  const badCheck = path.join(root, "bad-check.sh");
  await writeFile(
    badCheck,
    '#!/bin/sh\necho \'{"protocol":1,"result":{"root":"/tmp","conformant":true,"markdown_count":1,"concept_count":0,"reserved_count":0,"diagnostics":[{"code":"OKF001","severity":"error","path":"a.md","message":"bad"}]}}\'\n',
    { mode: 0o755 },
  );
  await expect(checkBundle(root, { rustCore: badCheck })).rejects.toBeInstanceOf(RustCoreError);

  const missingClassification = path.join(root, "missing-class.sh");
  await writeFile(
    missingClassification,
    '#!/bin/sh\necho \'{"protocol":1,"result":{"root":"/tmp","conformant":true,"markdown_count":0,"concept_count":0,"reserved_count":0,"diagnostics":[]}}\'\n',
    { mode: 0o755 },
  );
  await expect(
    checkBundle(root, { classify: true, rustCore: missingClassification }),
  ).rejects.toBeInstanceOf(RustCoreError);

  const missingDigests = path.join(root, "missing-digests.sh");
  await writeFile(
    missingDigests,
    '#!/bin/sh\necho \'{"protocol":1,"result":{"root":"/tmp","types":[]}}\'\n',
    { mode: 0o755 },
  );
  await expect(
    inventoryBundle(root, { digests: true, rustCore: missingDigests }),
  ).rejects.toBeInstanceOf(RustCoreError);

  const badGraph = path.join(root, "bad-graph.sh");
  await writeFile(
    badGraph,
    '#!/bin/sh\necho \'{"protocol":1,"result":{"root":"/tmp","nodes":2,"edges":1,"weakly_connected_components":2,"strongly_connected_components":1,"directed_acyclic":true}}\'\n',
    { mode: 0o755 },
  );
  await expect(graphBundle(root, { rustCore: badGraph })).rejects.toBeInstanceOf(RustCoreError);

  const nullClassification = path.join(root, "null-class.sh");
  await writeFile(
    nullClassification,
    '#!/bin/sh\necho \'{"protocol":1,"result":{"root":"/tmp","conformant":true,"markdown_count":0,"concept_count":0,"reserved_count":0,"diagnostics":[],"classification":null}}\'\n',
    { mode: 0o755 },
  );
  await expect(
    checkBundle(root, { classify: false, rustCore: nullClassification }),
  ).rejects.toBeInstanceOf(RustCoreError);

  const overlapClassification = path.join(root, "overlap-class.sh");
  await writeFile(
    overlapClassification,
    '#!/bin/sh\necho \'{"protocol":1,"result":{"root":"/tmp","conformant":true,"markdown_count":1,"concept_count":1,"reserved_count":0,"diagnostics":[],"classification":{"concepts":["a.md"],"reserved":["a.md"],"ignored":[],"invalid_or_untyped":[]}}}\'\n',
    { mode: 0o755 },
  );
  await expect(
    checkBundle(root, { classify: true, rustCore: overlapClassification }),
  ).rejects.toBeInstanceOf(RustCoreError);

  const nullDigests = path.join(root, "null-digests.sh");
  await writeFile(
    nullDigests,
    '#!/bin/sh\necho \'{"protocol":1,"result":{"root":"/tmp","types":[],"digests":null}}\'\n',
    { mode: 0o755 },
  );
  await expect(
    inventoryBundle(root, { digests: false, rustCore: nullDigests }),
  ).rejects.toBeInstanceOf(RustCoreError);

  const aborted = AbortSignal.abort(new Error("cancelled"));
  await expect(parseTexts([], { signal: aborted })).rejects.toThrow("cancelled");
  await expect(renderDocuments([], { signal: aborted })).rejects.toThrow("cancelled");
  await expect(parseDocument(invalidUtf8, { signal: aborted })).rejects.toThrow("cancelled");

  const badZeroEdgeGraph = path.join(root, "bad-zero-edge-graph.sh");
  await writeFile(
    badZeroEdgeGraph,
    '#!/bin/sh\necho \'{"protocol":1,"result":{"root":"/tmp","nodes":2,"edges":0,"weakly_connected_components":1,"strongly_connected_components":2,"directed_acyclic":true}}\'\n',
    { mode: 0o755 },
  );
  await expect(graphBundle(root, { rustCore: badZeroEdgeGraph })).rejects.toBeInstanceOf(
    RustCoreError,
  );

  for (const [name, payload] of [
    [
      "bad-dag-wcc",
      '{"protocol":1,"result":{"root":"/tmp","nodes":2,"edges":1,"weakly_connected_components":2,"strongly_connected_components":2,"directed_acyclic":true}}',
    ],
    [
      "bad-cyclic-edges",
      '{"protocol":1,"result":{"root":"/tmp","nodes":2,"edges":1,"weakly_connected_components":1,"strongly_connected_components":1,"directed_acyclic":false}}',
    ],
    [
      "bad-forest-edges",
      '{"protocol":1,"result":{"root":"/tmp","nodes":3,"edges":1,"weakly_connected_components":1,"strongly_connected_components":3,"directed_acyclic":true}}',
    ],
  ] as const) {
    const script = path.join(root, `${name}.sh`);
    await writeFile(script, `#!/bin/sh\necho '${payload}'\n`, { mode: 0o755 });
    await expect(graphBundle(root, { rustCore: script })).rejects.toBeInstanceOf(RustCoreError);
  }

  const hyphenDir = path.join(root, "hyphen-bundle");
  await mkdir(hyphenDir);
  await writeFile(path.join(hyphenDir, "-draft.md"), "---\ntype: Note\n---\n\n# Draft\n");
  await writeFile(path.join(hyphenDir, "keep.md"), "---\ntype: Note\n---\n\n# Keep\n");
  const filtered = await loadBundle(hyphenDir, { exclude: ["-draft.md"] });
  expect(filtered.concepts.map((concept) => concept.path)).toEqual(["keep.md"]);
});
