import { execFile } from "node:child_process";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { promisify } from "node:util";

import { expect, test } from "vitest";

import { runCli } from "../src/cli.js";
import { ensureTestRustCore } from "./test-env.js";

const rustCore = ensureTestRustCore();
const execFileAsync = promisify(execFile);

test("runCli forwards help and check exit codes to okf-core", async () => {
  expect(await runCli(["--help"], { rustCore })).toBe(0);

  const root = await mkdtemp(path.join(tmpdir(), "okf-cli-test-"));
  try {
    await writeFile(path.join(root, "valid.md"), "---\ntype: Note\n---\n# Valid\n", "utf8");
    const valid = await execFileAsync(rustCore, ["check", root]);
    expect(JSON.parse(valid.stdout)).toMatchObject({ conformant: true, concept_count: 1 });
    expect(await runCli(["check", root], { rustCore })).toBe(0);

    await writeFile(path.join(root, "invalid.md"), "# Missing frontmatter\n", "utf8");
    expect(await runCli(["check", root], { rustCore })).toBe(1);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
