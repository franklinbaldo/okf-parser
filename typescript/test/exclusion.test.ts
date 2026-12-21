import { mkdtemp, mkdir, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";

import { expect, test } from "vitest";

import { ExclusionRules, checkBundle, discoverMarkdown } from "../src/core.js";

interface PathCase {
  readonly path: string;
  readonly is_dir?: boolean;
  readonly excluded: boolean;
}

interface ExclusionCase {
  readonly name: string;
  readonly patterns: readonly string[];
  readonly paths: readonly PathCase[];
}

const cases = JSON.parse(
  await readFile(new URL("../../conformance/exclusion.json", import.meta.url), "utf8"),
) as readonly ExclusionCase[];

async function write(root: string, relative: string, content: string): Promise<void> {
  const target = path.join(root, relative);
  await mkdir(path.dirname(target), { recursive: true });
  await writeFile(target, content, "utf8");
}

test.each(cases)("matching follows shared conformance: $name", ({ patterns, paths }) => {
  const rules = new ExclusionRules(patterns);
  for (const item of paths) {
    expect(rules.excludes(item.path, { isDir: item.is_dir ?? false }), item.path).toBe(
      item.excluded,
    );
  }
});

test("a negation is visible to the walk", () => {
  expect(new ExclusionRules(["vendor"]).hasNegation).toBe(false);
  expect(new ExclusionRules(["vendor", "!vendor/knowledge"]).hasNegation).toBe(true);
});

test("a negation re-includes knowledge inside an excluded directory", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-exclusion-"));
  await write(root, "vendor/dep/guide.md", "# Guide\n");
  await write(root, "vendor/knowledge/tarefa.md", "---\ntype: Work Item\n---\n\n# Tarefa\n");
  await write(root, ".okfignore", "vendor\n!vendor/knowledge\n");

  const found = await discoverMarkdown(root);
  const report = await checkBundle(root);

  expect(found.map((item) => path.relative(root, item))).toEqual([
    path.join("vendor", "knowledge", "tarefa.md"),
  ]);
  expect(report.conformant).toBe(true);
  expect(report.concept_count).toBe(1);
});

test("an excluded directory is still pruned without any negation", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-exclusion-"));
  await write(root, "vendor/dep/guide.md", "# Guide\n");
  await write(root, "items/tarefa.md", "---\ntype: Work Item\n---\n\n# Tarefa\n");
  await write(root, ".okfignore", "vendor\n");

  const found = await discoverMarkdown(root);

  expect(found.map((item) => path.relative(root, item))).toEqual([
    path.join("items", "tarefa.md"),
  ]);
});

test("escaped backslashes before trailing slash preserve directory-only matching", () => {
  const rules = new ExclusionRules(["dir\\\\/"]);
  expect(rules.excludes("dir\\", { isDir: true })).toBe(true);
  expect(rules.excludes("dir\\", { isDir: false })).toBe(false);
  expect(rules.excludes("dir\\/note.md")).toBe(true);
});

test("escaped closing brackets inside character classes are matched cleanly", () => {
  const escapedBracket = new ExclusionRules(["[\\]].md"]);
  expect(escapedBracket.excludes("].md")).toBe(true);
  expect(escapedBracket.excludes("a.md")).toBe(false);

  const mixedClass = new ExclusionRules(["/[a\\]b].md"]);
  expect(mixedClass.excludes("a.md")).toBe(true);
  expect(mixedClass.excludes("].md")).toBe(true);
  expect(mixedClass.excludes("b.md")).toBe(true);
  expect(mixedClass.excludes("c.md")).toBe(false);

  const negatedEscaped = new ExclusionRules(["/[!\\]].md"]);
  expect(negatedEscaped.excludes("].md")).toBe(false);
  expect(negatedEscaped.excludes("x.md")).toBe(true);

  const unclosedClass = new ExclusionRules(["/[abc.md"]);
  expect(unclosedClass.excludes("[abc.md")).toBe(true);
  expect(unclosedClass.excludes("a.md")).toBe(false);

  const reversedRange = new ExclusionRules(["/[z-a].md"]);
  expect(reversedRange.excludes("[z-a].md")).toBe(true);
});

test("ExclusionRules.read strips leading UTF-8 BOM from .okfignore", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-ignore-bom-"));
  await writeFile(path.join(root, ".okfignore"), "\uFEFFdraft.md\n", "utf8");
  const rules = await ExclusionRules.read(root);
  expect(rules.excludes("draft.md")).toBe(true);
});
