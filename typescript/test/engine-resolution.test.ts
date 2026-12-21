import { mkdtemp, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";

import { describe, expect, test } from "vitest";

import { OkfParserError, loadBundle } from "../src/index.js";
import {
  NATIVE_PROTOCOL_VERSION,
  RustCoreError,
  callRustProtocol,
  nativePackageNameFor,
  requireRustCore,
  resolveRustCore,
  runRustProcess,
  rustLoadBundle,
  rustMarkdownFactsBatch,
} from "../src/rust-core.js";

describe("Rust engine resolution and protocol", () => {
  test("explicit path wins over environment", () => {
    expect(
      resolveRustCore({
        explicit: "/explicit/core",
        environment: { OKF_CORE: "/env/core", PATH: "" },
      }),
    ).toBe("/explicit/core");
  });

  test("rejects empty explicit executable path and missing ambient binary", () => {
    expect(() => resolveRustCore({ explicit: "" })).toThrow(RustCoreError);
    expect(() => resolveRustCore({ explicit: "   " })).toThrow(RustCoreError);
    expect(() => requireRustCore({ explicit: "" })).toThrow(RustCoreError);
    expect(() => requireRustCore({ environment: { OKF_CORE: "", PATH: "" } })).toThrow(
      RustCoreError,
    );
    expect(resolveRustCore({ environment: { OKF_CORE: "   ", PATH: "" } })).toBeUndefined();
  });

  test("environment and PATH resolution", async () => {
    const directory = await mkdtemp(path.join(os.tmpdir(), "okf-core-path-"));
    const binary = path.join(
      directory,
      process.platform === "win32" ? "okf-core.exe" : "okf-core",
    );
    await writeFile(binary, "fixture");
    expect(resolveRustCore({ environment: { OKF_CORE: "/env/core", PATH: directory } })).toBe(
      "/env/core",
    );
    expect(resolveRustCore({ environment: { PATH: directory } })).toBe(binary);
    expect(resolveRustCore({ environment: { PATH: "" } })).toBeUndefined();
    expect(requireRustCore({ environment: { PATH: directory } })).toBe(binary);
  });

  test("loadBundle validates readConcurrency before resolving or spawning Rust", async () => {
    const root = await mkdtemp(path.join(os.tmpdir(), "okf-engine-concurrency-"));
    await expect(loadBundle(root, { readConcurrency: 0, rustCore: "" })).rejects.toMatchObject({
      name: "OkfParserError",
      code: "OKF_READ_CONCURRENCY",
    } satisfies Partial<OkfParserError>);
    await expect(
      loadBundle(root, { readConcurrency: 0, rustCore: path.join(root, "missing") }),
    ).rejects.toMatchObject({ code: "OKF_READ_CONCURRENCY" });
  });

  test("runRustProcess wraps spawn errors, guards stdin EPIPE, and escalates abort to SIGKILL", async () => {
    const missing = "/nonexistent/okf-core-missing-binary";
    const spawnOutcome = await runRustProcess({ executable: missing, args: [] });
    expect(spawnOutcome.kind).toBe("spawn_error");
    await expect(rustLoadBundle("/tmp", missing, { readConcurrency: 1 })).rejects.toBeInstanceOf(
      RustCoreError,
    );
    await expect(
      rustMarkdownFactsBatch(["# Large\n".repeat(1000)], process.execPath),
    ).rejects.toBeInstanceOf(RustCoreError);

    const immediateExitOutcome = await runRustProcess({
      executable: process.execPath,
      args: ["-e", "process.exit(0)"],
      stdinData: "x".repeat(64 * 1024),
    });
    expect(immediateExitOutcome.kind).toBe("exited");

    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), 30);
    const abortOutcome = await runRustProcess({
      executable: process.execPath,
      args: ["-e", "process.on('SIGTERM', () => {}); setInterval(() => {}, 1000);"],
      signal: controller.signal,
      abortGraceMs: 50,
    });
    clearTimeout(timer);
    expect(abortOutcome.kind).toBe("aborted");
  });

  test("validates protocol-1 envelopes and maps error kinds", async () => {
    expect(NATIVE_PROTOCOL_VERSION).toBe(1);
    const badGrace = await runRustProcess({
      executable: process.execPath,
      args: ["-e", "process.exit(0)"],
      abortGraceMs: -1,
    });
    expect(badGrace.kind).toBe("spawn_error");

    const scriptDir = await mkdtemp(path.join(os.tmpdir(), "okf-fake-rust-"));
    const badLoad = path.join(scriptDir, "bad-load.sh");
    await writeFile(
      badLoad,
      '#!/bin/sh\necho \'{"protocol":2,"root":"/tmp","concepts":[],"reserved":[],"links":[],"diagnostics":[],"markdown_count":0}\'\n',
      { mode: 0o755 },
    );
    await expect(rustLoadBundle("/tmp", badLoad, { readConcurrency: 1 })).rejects.toBeInstanceOf(
      RustCoreError,
    );

    const badFacts = path.join(scriptDir, "bad-facts.sh");
    await writeFile(badFacts, '#!/bin/sh\necho \'[{"links":[],"headings":[[7,"bad"]]}]\'\n', {
      mode: 0o755,
    });
    await expect(rustMarkdownFactsBatch(["# ok"], badFacts)).rejects.toBeInstanceOf(RustCoreError);

    const badEnvelope = path.join(scriptDir, "bad-envelope.sh");
    await writeFile(badEnvelope, '#!/bin/sh\necho \'{"protocol":1,"result":{},"error":{"kind":"io","message":"x"}}\'\n', {
      mode: 0o755,
    });
    await expect(callRustProtocol("__fake", {}, { rustCore: badEnvelope })).rejects.toBeInstanceOf(
      RustCoreError,
    );

    const mappedErr = path.join(scriptDir, "mapped-err.sh");
    await writeFile(
      mappedErr,
      '#!/bin/sh\necho \'{"protocol":1,"error":{"kind":"query","message":"bad sql"}}\'\n',
      { mode: 0o755 },
    );
    class CustomError extends Error {}
    await expect(
      callRustProtocol("__fake", {}, {
        rustCore: mappedErr,
        errors: { query: (message) => new CustomError(message) },
      }),
    ).rejects.toThrow(CustomError);
  });

  test("maps all five supported platform/arch pairs to native companion packages", () => {
    expect(nativePackageNameFor("linux", "x64")).toBe("@franklinbaldo/okf-parser-native-linux-x64");
    expect(nativePackageNameFor("linux", "arm64")).toBe(
      "@franklinbaldo/okf-parser-native-linux-arm64",
    );
    expect(nativePackageNameFor("darwin", "x64")).toBe(
      "@franklinbaldo/okf-parser-native-darwin-x64",
    );
    expect(nativePackageNameFor("darwin", "arm64")).toBe(
      "@franklinbaldo/okf-parser-native-darwin-arm64",
    );
    expect(nativePackageNameFor("win32", "x64")).toBe("@franklinbaldo/okf-parser-native-win32-x64");
    expect(nativePackageNameFor("freebsd", "x64")).toBeUndefined();
    expect(nativePackageNameFor("win32", "arm64")).toBeUndefined();
    expect(nativePackageNameFor("linux", "ia32")).toBeUndefined();
  });

  test("rejects missing protocol, invalid link origin, invalid graph, and ignores directory on PATH", async () => {
    const { mkdir, rm } = await import("node:fs/promises");
    const tempDir = await mkdtemp(path.join(os.tmpdir(), "okf-fsm-rust-core-"));
    try {
      const fakeDirBinary = path.join(
        tempDir,
        process.platform === "win32" ? "okf-core.exe" : "okf-core",
      );
      await mkdir(fakeDirBinary);
      expect(resolveRustCore({ environment: { PATH: tempDir } })).toBeUndefined();

      const missingProtocol = path.join(tempDir, "no-protocol.sh");
      await writeFile(
        missingProtocol,
        '#!/bin/sh\necho \'{"root":"/tmp","concepts":[],"reserved":[],"links":[],"diagnostics":[],"markdown_count":0}\'\n',
        { mode: 0o755 },
      );
      await expect(
        rustLoadBundle("/tmp", missingProtocol, { readConcurrency: 1 }),
      ).rejects.toBeInstanceOf(RustCoreError);

      const badOrigin = path.join(tempDir, "bad-origin.sh");
      await writeFile(
        badOrigin,
        '#!/bin/sh\necho \'{"protocol":1,"root":"/tmp","concepts":[],"reserved":[],"links":[{"source_id":"a","raw_target":"b.md","target_id":null,"exists":false,"origin":"frontmatter"}],"diagnostics":[],"markdown_count":0}\'\n',
        { mode: 0o755 },
      );
      await expect(
        rustLoadBundle("/tmp", badOrigin, { readConcurrency: 1 }),
      ).rejects.toBeInstanceOf(RustCoreError);

      const badGraph = path.join(tempDir, "bad-graph.sh");
      await writeFile(
        badGraph,
        '#!/bin/sh\necho \'{"protocol":1,"root":"/tmp","concepts":[],"reserved":[],"links":[],"diagnostics":[],"markdown_count":0,"graph":{"nodes":0,"edges":0,"weakly_connected_components":0,"strongly_connected_components":0,"directed_acyclic":false}}\'\n',
        { mode: 0o755 },
      );
      await expect(
        rustLoadBundle("/tmp", badGraph, { readConcurrency: 1 }),
      ).rejects.toBeInstanceOf(RustCoreError);

      const badCount = path.join(tempDir, "bad-count.sh");
      await writeFile(
        badCount,
        '#!/bin/sh\necho \'{"protocol":1,"root":"/tmp","concepts":[],"reserved":[{"path":"index.md","filename":"index.md","body":""}],"links":[],"diagnostics":[],"markdown_count":0}\'\n',
        { mode: 0o755 },
      );
      await expect(
        rustLoadBundle("/tmp", badCount, { readConcurrency: 1 }),
      ).rejects.toBeInstanceOf(RustCoreError);

      await expect(
        callRustProtocol("__fake", undefined, { rustCore: badCount }),
      ).rejects.toBeInstanceOf(RustCoreError);

      const missingGraph = path.join(tempDir, "missing-graph.sh");
      await writeFile(
        missingGraph,
        '#!/bin/sh\necho \'{"protocol":1,"root":"/tmp","concepts":[],"reserved":[],"links":[],"diagnostics":[],"markdown_count":0}\'\n',
        { mode: 0o755 },
      );
      await expect(
        rustLoadBundle("/tmp", missingGraph, { readConcurrency: 1 }),
      ).rejects.toBeInstanceOf(RustCoreError);

      const oversizeGraph = path.join(tempDir, "oversize-graph.sh");
      await writeFile(
        oversizeGraph,
        '#!/bin/sh\necho \'{"protocol":1,"root":"/tmp","concepts":[],"reserved":[],"links":[],"diagnostics":[],"markdown_count":0,"graph":{"nodes":1,"edges":0,"weakly_connected_components":1,"strongly_connected_components":1,"directed_acyclic":true}}\'\n',
        { mode: 0o755 },
      );
      await expect(
        rustLoadBundle("/tmp", oversizeGraph, { readConcurrency: 1 }),
      ).rejects.toBeInstanceOf(RustCoreError);
    } finally {
      await rm(tempDir, { recursive: true, force: true });
    }
  });
});
