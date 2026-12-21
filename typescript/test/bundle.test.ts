import { mkdtemp, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";

import { expect, test } from "vitest";

import { readUtf8Ordered, type ReadUtf8Result } from "../src/core.js";
import {
  checkBundle,
  discoverMarkdown,
  graphBundle,
  inventoryBundle,
  loadBundle,
} from "../src/index.js";

async function bundle(): Promise<string> {
  const root = await mkdtemp(path.join(tmpdir(), "okf-parser-ts-"));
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

test("validates, inventories, and projects the graph", async () => {
  const root = await bundle();
  const report = await checkBundle(root);
  expect(report).toMatchObject({
    conformant: true,
    markdown_count: 3,
    concept_count: 2,
    reserved_count: 1,
    diagnostics: [],
  });
  expect(await inventoryBundle(root)).toMatchObject({
    types: [{ concept_type: "Reference", concept_count: 2 }],
  });
  // `related: two.md` is producer metadata; only [Two](two.md) is a relation.
  expect(await graphBundle(root)).toMatchObject({
    nodes: 2,
    edges: 1,
    weakly_connected_components: 1,
    strongly_connected_components: 2,
    directed_acyclic: true,
  });
});

test("bounded read-ahead preserves path order and isolates decode failures", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-parser-ts-read-ahead-"));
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
  await expect(loadBundle(root, { readConcurrency: 0 })).rejects.toMatchObject({
    code: "OKF_READ_CONCURRENCY",
  });
});

test("bounded read-ahead admits no work after cancellation", async () => {
  const controller = new AbortController();
  const admitted: string[] = [];
  let releaseFirst: (() => void) | undefined;
  const firstBlocked = new Promise<void>((resolve) => {
    releaseFirst = resolve;
  });
  const read = async (filePath: string): Promise<ReadUtf8Result> => {
    admitted.push(filePath);
    if (filePath === "a.md") await firstBlocked;
    return { ok: true, filePath, text: "", byteLength: 0 };
  };
  const iterator = readUtf8Ordered(
    ["a.md", "b.md", "c.md"],
    1,
    controller.signal,
    read,
  );
  const pending = iterator.next();
  await Promise.resolve();
  expect(admitted).toEqual(["a.md"]);

  controller.abort();
  releaseFirst?.();

  await expect(pending).rejects.toMatchObject({ name: "AbortError" });
  expect(admitted).toEqual(["a.md"]);

  const alreadyAborted = new AbortController();
  alreadyAborted.abort();
  const neverAdmitted: string[] = [];
  const abortedIterator = readUtf8Ordered(
    ["d.md"],
    1,
    alreadyAborted.signal,
    async (filePath) => {
      neverAdmitted.push(filePath);
      return { ok: true, filePath, text: "", byteLength: 0 };
    },
  );
  await expect(abortedIterator.next()).rejects.toMatchObject({ name: "AbortError" });
  expect(neverAdmitted).toEqual([]);
});

test("readUtf8Ordered validates concurrency and prevents unhandled rejection of orphaned promises on early return", async () => {
  await expect(readUtf8Ordered(["a.md"], 0).next()).rejects.toMatchObject({
    code: "OKF_READ_CONCURRENCY",
  });
  await expect(readUtf8Ordered(["a.md"], -2).next()).rejects.toMatchObject({
    code: "OKF_READ_CONCURRENCY",
  });

  let rejectSecond: ((reason?: unknown) => void) | undefined;
  const secondPromise = new Promise<ReadUtf8Result>((_resolve, reject) => {
    rejectSecond = reject;
  });
  const iterator = readUtf8Ordered(
    ["a.md", "b.md"],
    2,
    undefined,
    async (filePath) => {
      if (filePath === "a.md") return { ok: true, filePath, text: "", byteLength: 0 };
      return secondPromise;
    },
  );
  const first = await iterator.next();
  expect(first.value).toEqual({ ok: true, filePath: "a.md", text: "", byteLength: 0 });
  await iterator.return(undefined);
  rejectSecond?.(new Error("orphaned read failed"));
  await new Promise((resolve) => setTimeout(resolve, 10));
});

test("iterative Tarjan SCC handles cycles, self-loops, and deep graphs without stack overflow", async () => {
  const cyclic = await mkdtemp(path.join(tmpdir(), "okf-tarjan-cycle-"));
  await writeFile(path.join(cyclic, "a.md"), "---\ntype: Node\n---\n[B](b.md)\n");
  await writeFile(path.join(cyclic, "b.md"), "---\ntype: Node\n---\n[A](a.md)\n");
  await writeFile(path.join(cyclic, "self.md"), "---\ntype: Node\n---\n[Self](self.md)\n");
  expect(await graphBundle(cyclic)).toMatchObject({
    nodes: 3,
    edges: 3,
    weakly_connected_components: 2,
    strongly_connected_components: 2,
    directed_acyclic: false,
  });

  const deep = await mkdtemp(path.join(tmpdir(), "okf-tarjan-deep-"));
  const count = 3500;
  for (let start = 0; start < count; start += 100) {
    const end = Math.min(count, start + 100);
    await Promise.all(
      Array.from({ length: end - start }, (_, offset) => {
        const idx = start + offset;
        const link = idx + 1 < count ? `[Next](n${String(idx + 1).padStart(4, "0")}.md)\n` : "";
        return writeFile(
          path.join(deep, `n${String(idx).padStart(4, "0")}.md`),
          `---\ntype: Chain\n---\n${link}`,
        );
      }),
    );
  }
  expect(await graphBundle(deep, { readConcurrency: 64 })).toMatchObject({
    nodes: count,
    edges: count - 1,
    weakly_connected_components: 1,
    strongly_connected_components: count,
    directed_acyclic: true,
  });
});

test("resolveLocalTarget rejects parent '..' escape", async () => {
  const { resolveLocalTarget } = await import("../src/core.js");
  const root = await mkdtemp(path.join(tmpdir(), "okf-target-escape-"));
  expect(resolveLocalTarget(root, path.join(root, "a.md"), "..")).toBeNull();
});
