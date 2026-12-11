import { type ChildProcess, spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

import type { Bundle, Diagnostic, MarkdownFacts } from "./core.js";

export type EngineMode = "auto" | "native";

export type EngineSelection =
  | { readonly kind: "native" }
  | { readonly kind: "auto"; readonly rustBinary?: string }
  | { readonly kind: "rust"; readonly rustBinary?: string };

export type ResolvedEngine =
  | { readonly kind: "native" }
  | { readonly kind: "rust"; readonly executable: string };

export interface RustProcessSpec {
  readonly executable: string;
  readonly args: readonly string[];
  readonly stdinData?: string;
  readonly signal?: AbortSignal;
  readonly abortGraceMs?: number;
}

export type ProcessOutcome =
  | { readonly kind: "exited"; readonly code: number; readonly stdout: Buffer; readonly stderr: Buffer }
  | { readonly kind: "signaled"; readonly signal: NodeJS.Signals; readonly stdout: Buffer; readonly stderr: Buffer }
  | { readonly kind: "spawn_error"; readonly error: unknown; readonly stdout: Buffer; readonly stderr: Buffer }
  | { readonly kind: "aborted"; readonly stdout: Buffer; readonly stderr: Buffer };

export class RustCoreError extends Error {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = "RustCoreError";
  }
}

const require = createRequire(import.meta.url);
const DEFAULT_ABORT_GRACE_MS = 250;

function binaryName(): string {
  return process.platform === "win32" ? "okf-core.exe" : "okf-core";
}

function nativePackageName(): string | undefined {
  if (process.platform === "linux" && process.arch === "x64") {
    return "@franklinbaldo/okf-parser-native-linux-x64";
  }
  return undefined;
}

function installedNativePackageCore(): string | undefined {
  const packageName = nativePackageName();
  if (packageName === undefined) return undefined;
  try {
    const manifest = require.resolve(`${packageName}/package.json`);
    const candidate = path.join(path.dirname(manifest), "bin", binaryName());
    return existsSync(candidate) ? candidate : undefined;
  } catch {
    return undefined;
  }
}

export function packagedRustCore(): string | undefined {
  const local = fileURLToPath(new URL(`../native/${binaryName()}`, import.meta.url));
  if (existsSync(local)) return local;
  return installedNativePackageCore();
}

function pathRustCore(environment: NodeJS.ProcessEnv): string | undefined {
  for (const directory of (environment.PATH ?? "").split(path.delimiter)) {
    if (directory === "") continue;
    const candidate = path.join(directory, binaryName());
    if (existsSync(candidate)) return candidate;
  }
  return undefined;
}

function resolveExplicitBinary(rustBinary: string): string {
  if (rustBinary.trim() === "") {
    throw new RustCoreError("explicit Rust core executable path must not be empty");
  }
  return rustBinary;
}

function findAmbientRustBinary(environment: NodeJS.ProcessEnv): string | undefined {
  const packaged = packagedRustCore();
  if (packaged !== undefined) return packaged;
  if (environment.OKF_CORE !== undefined && environment.OKF_CORE !== "") return environment.OKF_CORE;
  return pathRustCore(environment);
}

export function engineSelectionFromOptions(
  options: {
    readonly engine?: EngineMode;
    readonly explicit?: string;
  } = {},
): EngineSelection {
  const engine = options.engine ?? "auto";
  if (engine === "native") return { kind: "native" };
  if (engine !== "auto") throw new TypeError(`unsupported OKF engine mode: ${String(engine)}`);
  return options.explicit === undefined
    ? { kind: "auto" }
    : { kind: "auto", rustBinary: options.explicit };
}

export function resolveEngine(
  selection: EngineSelection,
  environment: NodeJS.ProcessEnv = process.env,
): ResolvedEngine {
  switch (selection.kind) {
    case "native":
      return { kind: "native" };
    case "auto": {
      if (selection.rustBinary !== undefined) {
        return { kind: "rust", executable: resolveExplicitBinary(selection.rustBinary) };
      }
      const ambient = findAmbientRustBinary(environment);
      return ambient === undefined ? { kind: "native" } : { kind: "rust", executable: ambient };
    }
    case "rust": {
      if (selection.rustBinary !== undefined) {
        return { kind: "rust", executable: resolveExplicitBinary(selection.rustBinary) };
      }
      const ambient = findAmbientRustBinary(environment);
      if (ambient === undefined) {
        throw new RustCoreError("Rust core executable not found");
      }
      return { kind: "rust", executable: ambient };
    }
  }
}

export function resolveRustCore(
  options: {
    readonly engine?: EngineMode;
    readonly explicit?: string;
    readonly environment?: NodeJS.ProcessEnv;
  } = {},
): string | undefined {
  const resolved = resolveEngine(
    engineSelectionFromOptions(options),
    options.environment ?? process.env,
  );
  return resolved.kind === "rust" ? resolved.executable : undefined;
}

export async function runRustProcess(spec: RustProcessSpec): Promise<ProcessOutcome> {
  if (spec.signal?.aborted) {
    return { kind: "aborted", stdout: Buffer.alloc(0), stderr: Buffer.alloc(0) };
  }
  if (spec.executable.trim() === "") {
    return {
      kind: "spawn_error",
      error: new RustCoreError("Rust core executable path must not be empty"),
      stdout: Buffer.alloc(0),
      stderr: Buffer.alloc(0),
    };
  }

  let child: ChildProcess;
  try {
    child = spawn(spec.executable, [...spec.args], {
      stdio: [spec.stdinData === undefined ? "ignore" : "pipe", "pipe", "pipe"],
    });
  } catch (error) {
    return { kind: "spawn_error", error, stdout: Buffer.alloc(0), stderr: Buffer.alloc(0) };
  }

  const stdoutChunks: Buffer[] = [];
  const stderrChunks: Buffer[] = [];
  let aborted = false;
  let killTimer: ReturnType<typeof setTimeout> | undefined;

  const onStdout = (chunk: Buffer): void => {
    stdoutChunks.push(chunk);
  };
  const onStderr = (chunk: Buffer): void => {
    stderrChunks.push(chunk);
  };
  const onStdinError = (_error: Error): void => {
    // Prevent unhandled EPIPE / ERR_STREAM_DESTROYED when child exits early or fails to spawn.
  };

  const onAbort = (): void => {
    aborted = true;
    try {
      child.kill("SIGTERM");
    } catch {
      // Child may already have exited.
    }
    if (killTimer === undefined) {
      killTimer = setTimeout(() => {
        try {
          child.kill("SIGKILL");
        } catch {
          // Child may already have exited.
        }
      }, spec.abortGraceMs ?? DEFAULT_ABORT_GRACE_MS);
      killTimer.unref();
    }
  };

  let onError: ((error: Error) => void) | undefined;
  let onClose: ((code: number | null, signal: NodeJS.Signals | null) => void) | undefined;

  try {
    return await new Promise<ProcessOutcome>((resolve) => {
      let settled = false;
      const finish = (outcome: ProcessOutcome): void => {
        if (settled) return;
        settled = true;
        resolve(outcome);
      };

      onError = (error: Error): void => {
        const stdout = Buffer.concat(stdoutChunks);
        const stderr = Buffer.concat(stderrChunks);
        finish(
          aborted
            ? { kind: "aborted", stdout, stderr }
            : { kind: "spawn_error", error, stdout, stderr },
        );
      };

      onClose = (code: number | null, signal: NodeJS.Signals | null): void => {
        const stdout = Buffer.concat(stdoutChunks);
        const stderr = Buffer.concat(stderrChunks);
        if (aborted) {
          finish({ kind: "aborted", stdout, stderr });
        } else if (signal !== null) {
          finish({ kind: "signaled", signal, stdout, stderr });
        } else {
          finish({ kind: "exited", code: code ?? 1, stdout, stderr });
        }
      };

      child.stdout?.on("data", onStdout);
      child.stderr?.on("data", onStderr);
      child.stdin?.on("error", onStdinError);
      child.once("error", onError);
      child.once("close", onClose);
      spec.signal?.addEventListener("abort", onAbort, { once: true });

      if (spec.stdinData !== undefined && child.stdin !== null) {
        child.stdin.end(spec.stdinData);
      }
    });
  } finally {
    if (killTimer !== undefined) clearTimeout(killTimer);
    spec.signal?.removeEventListener("abort", onAbort);
    child.stdout?.off("data", onStdout);
    child.stderr?.off("data", onStderr);
    child.stdin?.off("error", onStdinError);
    if (onError !== undefined) child.off("error", onError);
    if (onClose !== undefined) child.off("close", onClose);
  }
}

function unwrapProcessStdout(
  outcome: ProcessOutcome,
  label: string,
  signal?: AbortSignal,
): Buffer {
  switch (outcome.kind) {
    case "aborted":
      signal?.throwIfAborted();
      throw new RustCoreError(`${label} aborted`);
    case "spawn_error":
      throw new RustCoreError(
        `failed to run ${label}: ${outcome.error instanceof Error ? outcome.error.message : String(outcome.error)}`,
        { cause: outcome.error },
      );
    case "signaled":
      throw new RustCoreError(
        outcome.stderr.toString("utf8").trim() || `${label} terminated by signal ${outcome.signal}`,
      );
    case "exited":
      if (outcome.code !== 0) {
        throw new RustCoreError(
          outcome.stderr.toString("utf8").trim() || `${label} exited with ${String(outcome.code)}`,
        );
      }
      return outcome.stdout;
  }
}

interface RustBundle {
  readonly root: string;
  readonly concepts: readonly Record<string, unknown>[];
  readonly reserved: readonly Record<string, unknown>[];
  readonly links: readonly Record<string, unknown>[];
  readonly diagnostics: readonly Diagnostic[];
  readonly markdown_count: number;
}

export async function rustLoadBundle(
  root: string,
  executable: string,
  options: {
    readonly exclude?: readonly string[];
    readonly readConcurrency: number;
    readonly signal?: AbortSignal;
  },
): Promise<Bundle> {
  const args = ["__engine-load", root, "--read-concurrency", String(options.readConcurrency)];
  for (const pattern of options.exclude ?? []) args.push("--exclude", pattern);
  const outcome = await runRustProcess({
    executable,
    args,
    ...(options.signal === undefined ? {} : { signal: options.signal }),
  });
  const stdout = unwrapProcessStdout(outcome, "okf", options.signal);
  try {
    const value = JSON.parse(stdout.toString("utf8")) as RustBundle;
    return Object.freeze({
      root: value.root,
      concepts: Object.freeze(
        value.concepts.map((item) =>
          Object.freeze({
            conceptId: item.concept_id,
            logicalKey: item.logical_key,
            path: item.path,
            conceptType: item.concept_type,
            title: item.title,
            description: item.description,
            sourceDigest: item.source_digest,
            parsedDigest: item.parsed_digest,
            frontmatterJson: item.frontmatter_json,
            body: item.body,
          }),
        ),
      ) as Bundle["concepts"],
      reserved: Object.freeze(
        value.reserved.map((item) =>
          Object.freeze({
            path: item.path,
            filename: item.filename,
            body: item.body,
          }),
        ),
      ) as Bundle["reserved"],
      links: Object.freeze(
        value.links.map((item) =>
          Object.freeze({
            sourceId: item.source_id,
            rawTarget: item.raw_target,
            targetId: item.target_id,
            exists: item.exists,
            origin: item.origin,
          }),
        ),
      ) as Bundle["links"],
      diagnostics: Object.freeze(value.diagnostics),
      markdownCount: value.markdown_count,
    });
  } catch (error) {
    throw new RustCoreError(
      `invalid okf load response: ${error instanceof Error ? error.message : String(error)}`,
    );
  }
}

export async function rustMarkdownFactsBatch(
  bodies: readonly string[],
  executable: string,
  signal?: AbortSignal,
): Promise<readonly MarkdownFacts[]> {
  const outcome = await runRustProcess({
    executable,
    args: ["__engine-facts"],
    stdinData: JSON.stringify({ documents: bodies }),
    ...(signal === undefined ? {} : { signal }),
  });
  const stdout = unwrapProcessStdout(outcome, "okf-core", signal);
  try {
    const payload: unknown = JSON.parse(stdout.toString("utf8"));
    if (!Array.isArray(payload) || payload.length !== bodies.length) {
      throw new Error("response cardinality does not match request");
    }
    return payload as readonly MarkdownFacts[];
  } catch (error) {
    throw new RustCoreError(
      `invalid okf-core response: ${error instanceof Error ? error.message : String(error)}`,
    );
  }
}
