import { readFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

import { describe, expect, test } from "vitest";

import {
  GitCommitMessageError,
  formatGitCommitMessage,
  parseGitCommitMessage,
  validateGitCommitMessage,
} from "../src/git-commit.js";
import { ensureTestRustCore } from "./test-env.js";

ensureTestRustCore();

interface ValidCase {
  readonly name: string;
  readonly source: string;
  readonly subject: string;
  readonly authored_metadata: Readonly<Record<string, unknown>>;
  readonly effective_frontmatter: Readonly<Record<string, unknown>>;
  readonly body: string;
  readonly has_envelope: boolean;
  readonly source_digest: string;
  readonly parsed_digest: string;
  readonly formatted: string;
}

interface InvalidCase {
  readonly name: string;
  readonly source: string;
  readonly code: string;
}

async function vectors(): Promise<{
  readonly valid: readonly ValidCase[];
  readonly invalid: readonly InvalidCase[];
}> {
  const here = path.dirname(fileURLToPath(import.meta.url));
  const text = await readFile(path.resolve(here, "../../conformance/git-commit-messages.json"), "utf8");
  return JSON.parse(text) as {
    readonly valid: readonly ValidCase[];
    readonly invalid: readonly InvalidCase[];
  };
}

describe("Git commit message conformance", () => {
  test("matches shared valid vectors via Rust", async () => {
    for (const item of (await vectors()).valid) {
      const parsed = await parseGitCommitMessage(item.source);
      expect(parsed.subject).toBe(item.subject);
      expect(parsed.authoredMetadata).toEqual(item.authored_metadata);
      expect(parsed.effectiveFrontmatter).toEqual(item.effective_frontmatter);
      expect(parsed.body).toBe(item.body);
      expect(parsed.hasEnvelope).toBe(item.has_envelope);
      expect(parsed.sourceDigest).toBe(item.source_digest);
      expect(parsed.parsedDigest).toBe(item.parsed_digest);

      const formatted = await formatGitCommitMessage(parsed);
      expect(formatted).toBe(item.formatted);
      const reparsed = await parseGitCommitMessage(formatted);
      expect(await formatGitCommitMessage(reparsed)).toBe(formatted);
      expect(reparsed.effectiveFrontmatter).toEqual(parsed.effectiveFrontmatter);
      expect(reparsed.body).toBe(parsed.body);
    }
  });

  test("matches shared invalid vectors via Rust", async () => {
    for (const item of (await vectors()).invalid) {
      try {
        await parseGitCommitMessage(item.source);
        throw new Error(`expected ${item.name} to fail`);
      } catch (error) {
        expect(error).toBeInstanceOf(GitCommitMessageError);
        expect((error as GitCommitMessageError).code).toBe(item.code);
      }
    }
  });

  test("policy can require envelopes without changing legacy parsing", async () => {
    const source = "Legacy commit\n\nStill readable.";
    expect((await parseGitCommitMessage(source)).hasEnvelope).toBe(false);
    await expect(validateGitCommitMessage(source, { requireEnvelope: true })).rejects.toThrow(
      /requires an OKF commit envelope/u,
    );
  });

  test("effective title and default type participate in parsed digest", async () => {
    const first = await parseGitCommitMessage("First subject\n\nSame body");
    const second = await parseGitCommitMessage("Second subject\n\nSame body");
    const typed = await parseGitCommitMessage(
      "First subject\n\n--- okf\ntype: Change\n---\n\nSame body",
    );

    expect(first.parsedDigest).not.toBe(second.parsedDigest);
    expect(first.parsedDigest).not.toBe(typed.parsedDigest);
  });

  test("reports accurate 1-based line numbers and rejects contradictory authoredMetadata", async () => {
    await expect(
      parseGitCommitMessage("Subject\n--- okf\ntype: Change\n---\nBody"),
    ).rejects.toMatchObject({ code: "GIT_MESSAGE_BODY_SEPARATOR", line: 5 });

    await expect(
      parseGitCommitMessage("Subject\n--- okf\ntype: Change\n"),
    ).rejects.toMatchObject({ code: "GIT_MESSAGE_UNTERMINATED_ENVELOPE", line: 2 });

    await expect(
      parseGitCommitMessage("Subject\n--- okf\ntitle: Override\n---"),
    ).rejects.toMatchObject({ code: "GIT_MESSAGE_RESERVED_KEY", line: 2 });

    const base = await parseGitCommitMessage("Plain subject\n\nBody");
    await expect(
      formatGitCommitMessage({
        ...base,
        hasEnvelope: false,
        authoredMetadata: { tag: "unexpected" },
      }),
    ).rejects.toMatchObject({ code: "GIT_MESSAGE_ENVELOPE" });
  });

  test("parses block scalars containing '--- ' and validates formatGitCommitMessage invariants", async () => {
    const parsed = await parseGitCommitMessage(
      "Subject\n\n--- okf\ntype: Change\nnote: |\n  before\n  --- \n  after\n---\n\nBody",
    );
    expect(parsed.authoredMetadata.note).toBe("before\n--- \nafter\n");

    const base = await parseGitCommitMessage("Plain subject\n\nBody");
    await expect(formatGitCommitMessage({ ...base, subject: "   " })).rejects.toBeInstanceOf(
      GitCommitMessageError,
    );
    await expect(
      formatGitCommitMessage({ ...base, subject: "Line 1\nLine 2" }),
    ).rejects.toBeInstanceOf(GitCommitMessageError);
    await expect(
      formatGitCommitMessage({ ...base, hasEnvelope: false, body: "--- okf\ntype: Change\n---" }),
    ).rejects.toBeInstanceOf(GitCommitMessageError);
    await expect(
      formatGitCommitMessage({
        ...base,
        hasEnvelope: true,
        authoredMetadata: { title: "Override" },
      }),
    ).rejects.toBeInstanceOf(GitCommitMessageError);
    await expect(
      formatGitCommitMessage({
        ...base,
        hasEnvelope: true,
        authoredMetadata: { type: "Change" },
        body: "text\n--- okf\ntype: Other\n---",
      }),
    ).rejects.toBeInstanceOf(GitCommitMessageError);
    await expect(
      formatGitCommitMessage({ ...base, hasEnvelope: false, body: "--- okf\rx" }),
    ).rejects.toMatchObject({ code: "GIT_MESSAGE_ENVELOPE" });
    await expect(
      formatGitCommitMessage({
        ...base,
        hasEnvelope: true,
        authoredMetadata: { type: "Change" },
        body: "a\r--- okf\rb",
      }),
    ).rejects.toMatchObject({ code: "GIT_MESSAGE_DUPLICATE_ENVELOPE" });
    await expect(
      formatGitCommitMessage({ ...base, subject: "\uFEFF" }),
    ).rejects.toMatchObject({ code: "GIT_MESSAGE_EMPTY_SUBJECT" });
    await expect(
      formatGitCommitMessage({ ...base, subject: "\uFEFFHello" }),
    ).rejects.toMatchObject({ code: "GIT_MESSAGE_SUBJECT_BOM" });
    await expect(
      formatGitCommitMessage({
        ...base,
        hasEnvelope: true,
        authoredMetadata: { type: "Change", count: 1 as unknown as string },
      }),
    ).rejects.toMatchObject({ code: "GIT_MESSAGE_YAML" });
  });

  test("rejects ambiguous or contradictory __git-commit wire responses with GIT_MESSAGE_PROTOCOL", async () => {
    const { mkdtemp, rm, writeFile } = await import("node:fs/promises");
    const { tmpdir } = await import("node:os");
    const tempDir = await mkdtemp(path.join(tmpdir(), "okf-git-proto-"));
    try {
      const hybrid = path.join(tempDir, "hybrid.sh");
      await writeFile(
        hybrid,
        '#!/bin/sh\necho \'{"protocol":1,"result":{"message":{},"invalid":{"code":"X","message":"y","line":null}}}\'\n',
        { mode: 0o755 },
      );
      await expect(parseGitCommitMessage("Subject", { rustCore: hybrid })).rejects.toMatchObject({
        code: "GIT_MESSAGE_PROTOCOL",
      });

      const contradictory = path.join(tempDir, "contradictory.sh");
      await writeFile(
        contradictory,
        '#!/bin/sh\necho \'{"protocol":1,"result":{"message":{"subject":"Subject","authored_metadata":{"k":"v"},"effective_frontmatter":{"type":"Commit","title":"Subject"},"body":"","has_envelope":false,"source_digest":"s","parsed_digest":"p"}}}\'\n',
        { mode: 0o755 },
      );
      await expect(
        parseGitCommitMessage("Subject", { rustCore: contradictory }),
      ).rejects.toMatchObject({ code: "GIT_MESSAGE_PROTOCOL" });
    } finally {
      await rm(tempDir, { recursive: true, force: true });
    }
  });
});
