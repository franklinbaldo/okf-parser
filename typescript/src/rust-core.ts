import { type ChildProcess, spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

import type { Bundle, Diagnostic, MarkdownFacts } from "./core.js";

export const NATIVE_PROTOCOL_VERSION = 1 as const;

export type ProtocolErrorKind =
  | "request"
  | "spec_template"
  | "declared_schema"
  | "relational_schema"
  | "query"
  | "io"
  | "schema_cast"
  | "schema_name_collision"
  | "graphql_name_collision"
  | "schema_reference"
  | "projection"
  | "schema_export";

const PROTOCOL_ERROR_KINDS: ReadonlySet<string> = new Set<ProtocolErrorKind>([
  "request",
  "spec_template",
  "declared_schema",
  "relational_schema",
  "query",
  "io",
  "schema_cast",
  "schema_name_collision",
  "graphql_name_collision",
  "schema_reference",
  "projection",
  "schema_export",
]);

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

export function nativePackageNameFor(
  platform: NodeJS.Platform,
  arch: string,
): string | undefined {
  if (platform === "linux" && arch === "x64") {
    return "@franklinbaldo/okf-parser-native-linux-x64";
  }
  if (platform === "linux" && arch === "arm64") {
    return "@franklinbaldo/okf-parser-native-linux-arm64";
  }
  if (platform === "darwin" && arch === "x64") {
    return "@franklinbaldo/okf-parser-native-darwin-x64";
  }
  if (platform === "darwin" && arch === "arm64") {
    return "@franklinbaldo/okf-parser-native-darwin-arm64";
  }
  if (platform === "win32" && arch === "x64") {
    return "@franklinbaldo/okf-parser-native-win32-x64";
  }
  return undefined;
}

function nativePackageName(): string | undefined {
  return nativePackageNameFor(process.platform, process.arch);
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
  const configured = environment.OKF_CORE?.trim();
  if (configured !== undefined && configured !== "") return configured;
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
  if (
    spec.abortGraceMs !== undefined &&
    (!Number.isFinite(spec.abortGraceMs) || spec.abortGraceMs < 0)
  ) {
    return {
      kind: "spawn_error",
      error: new RustCoreError("abortGraceMs must be a non-negative finite number"),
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
      if (spec.signal?.aborted) onAbort();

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

function expectObject(value: unknown, label: string): Readonly<Record<string, unknown>> {
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    throw new Error(`${label} must be an object`);
  }
  return value as Readonly<Record<string, unknown>>;
}

function expectArray(value: unknown, label: string): readonly unknown[] {
  if (!Array.isArray(value)) {
    throw new Error(`${label} must be an array`);
  }
  return value;
}

function expectString(value: unknown, label: string): string {
  if (typeof value !== "string") {
    throw new Error(`${label} must be a string`);
  }
  return value;
}

function expectNullableString(value: unknown, label: string): string | null {
  if (value !== null && typeof value !== "string") {
    throw new Error(`${label} must be a string or null`);
  }
  return value;
}

function expectBoolean(value: unknown, label: string): boolean {
  if (typeof value !== "boolean") {
    throw new Error(`${label} must be a boolean`);
  }
  return value;
}

function expectNonNegativeInt(value: unknown, label: string): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) {
    throw new Error(`${label} must be a non-negative integer`);
  }
  return value;
}

function validateBundleResponse(payload: unknown): Bundle {
  const value = expectObject(payload, "response");
  if ("protocol" in value && value.protocol !== 1) {
    throw new Error("protocol must be 1");
  }
  const root = expectString(value.root, "root");
  const markdownCount = expectNonNegativeInt(value.markdown_count, "markdown_count");
  const concepts = expectArray(value.concepts, "concepts").map((entry, index) => {
    const item = expectObject(entry, `concepts[${index}]`);
    return Object.freeze({
      conceptId: expectString(item.concept_id, `concepts[${index}].concept_id`),
      logicalKey: expectString(item.logical_key, `concepts[${index}].logical_key`),
      path: expectString(item.path, `concepts[${index}].path`),
      conceptType: expectString(item.concept_type, `concepts[${index}].concept_type`),
      title: expectNullableString(item.title, `concepts[${index}].title`),
      description: expectNullableString(item.description, `concepts[${index}].description`),
      sourceDigest: expectString(item.source_digest, `concepts[${index}].source_digest`),
      parsedDigest: expectString(item.parsed_digest, `concepts[${index}].parsed_digest`),
      frontmatterJson: expectString(item.frontmatter_json, `concepts[${index}].frontmatter_json`),
      body: expectString(item.body, `concepts[${index}].body`),
    });
  });
  const reserved = expectArray(value.reserved, "reserved").map((entry, index) => {
    const item = expectObject(entry, `reserved[${index}]`);
    const filename = expectString(item.filename, `reserved[${index}].filename`);
    if (filename !== "index.md" && filename !== "log.md") {
      throw new Error(`reserved[${index}].filename must be index.md or log.md`);
    }
    return Object.freeze({
      path: expectString(item.path, `reserved[${index}].path`),
      filename: filename as "index.md" | "log.md",
      body: expectString(item.body, `reserved[${index}].body`),
    });
  });
  const links = expectArray(value.links, "links").map((entry, index) => {
    const item = expectObject(entry, `links[${index}]`);
    const exists = expectBoolean(item.exists, `links[${index}].exists`);
    const targetId = expectNullableString(item.target_id, `links[${index}].target_id`);
    if (!exists && targetId !== null) {
      throw new Error(`links[${index}] cannot have target_id when exists is false`);
    }
    return Object.freeze({
      sourceId: expectString(item.source_id, `links[${index}].source_id`),
      rawTarget: expectString(item.raw_target, `links[${index}].raw_target`),
      targetId,
      exists,
      origin: expectString(item.origin, `links[${index}].origin`),
    });
  });
  const diagnostics: Diagnostic[] = expectArray(value.diagnostics, "diagnostics").map(
    (entry, index) => {
      const item = expectObject(entry, `diagnostics[${index}]`);
      const severity = expectString(item.severity, `diagnostics[${index}].severity`);
      if (severity !== "error" && severity !== "warning") {
        throw new Error(`diagnostics[${index}].severity must be error or warning`);
      }
      return Object.freeze({
        code: expectString(item.code, `diagnostics[${index}].code`),
        severity,
        path: expectString(item.path, `diagnostics[${index}].path`),
        message: expectString(item.message, `diagnostics[${index}].message`),
      });
    },
  );
  return Object.freeze({
    root,
    concepts: Object.freeze(concepts),
    reserved: Object.freeze(reserved),
    links: Object.freeze(links),
    diagnostics: Object.freeze(diagnostics),
    markdownCount,
  });
}

function validateFactsResponse(payload: unknown, expectedLength: number): readonly MarkdownFacts[] {
  const items = expectArray(payload, "response");
  if (items.length !== expectedLength) {
    throw new Error("response cardinality does not match request");
  }
  return Object.freeze(
    items.map((entry, index) => {
      const item = expectObject(entry, `facts[${index}]`);
      const links = expectArray(item.links, `facts[${index}].links`).map((link, linkIndex) =>
        expectString(link, `facts[${index}].links[${linkIndex}]`),
      );
      const headings = expectArray(item.headings, `facts[${index}].headings`).map(
        (heading, headingIndex) => {
          const tuple = expectArray(heading, `facts[${index}].headings[${headingIndex}]`);
          if (tuple.length !== 2) {
            throw new Error(`facts[${index}].headings[${headingIndex}] must be a 2-tuple`);
          }
          const level = tuple[0];
          const text = tuple[1];
          if (typeof level !== "number" || !Number.isSafeInteger(level) || level < 1 || level > 6) {
            throw new Error(`facts[${index}].headings[${headingIndex}][0] must be 1..6`);
          }
          return Object.freeze([
            level,
            expectString(text, `facts[${index}].headings[${headingIndex}][1]`),
          ] as const);
        },
      );
      return Object.freeze({
        links: Object.freeze(links),
        headings: Object.freeze(headings),
      });
    }),
  );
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
    return validateBundleResponse(JSON.parse(stdout.toString("utf8")));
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
    return validateFactsResponse(JSON.parse(stdout.toString("utf8")), bodies.length);
  } catch (error) {
    throw new RustCoreError(
      `invalid okf-core response: ${error instanceof Error ? error.message : String(error)}`,
    );
  }
}

export function requireRustCore(
  options: {
    readonly explicit?: string;
    readonly environment?: NodeJS.ProcessEnv;
  } = {},
): string {
  const selection: EngineSelection =
    options.explicit === undefined
      ? { kind: "rust" }
      : { kind: "rust", rustBinary: options.explicit };
  const resolved = resolveEngine(selection, options.environment ?? process.env);
  if (resolved.kind !== "rust") {
    throw new RustCoreError("Rust core executable not found");
  }
  return resolved.executable;
}

export async function callRustProtocol(
  command: string,
  request: unknown,
  options: {
    readonly rustCore?: string;
    readonly signal?: AbortSignal;
    readonly errors?: Partial<Record<ProtocolErrorKind, (message: string) => Error>>;
  } = {},
): Promise<Readonly<Record<string, unknown>>> {
  const executable = requireRustCore(
    options.rustCore === undefined ? {} : { explicit: options.rustCore },
  );
  const outcome = await runRustProcess({
    executable,
    args: [command],
    stdinData: JSON.stringify(request),
    ...(options.signal === undefined ? {} : { signal: options.signal }),
  });
  const stdout = unwrapProcessStdout(outcome, command, options.signal);

  let parsed: unknown;
  try {
    parsed = JSON.parse(stdout.toString("utf8"));
  } catch (error) {
    throw new RustCoreError(
      `invalid okf-core ${command} response: ${error instanceof Error ? error.message : String(error)}`,
    );
  }

  let envelope: Readonly<Record<string, unknown>>;
  try {
    envelope = expectObject(parsed, "response");
  } catch (error) {
    throw new RustCoreError(
      `invalid okf-core ${command} response: ${error instanceof Error ? error.message : String(error)}`,
    );
  }

  const keys = Object.keys(envelope);
  const hasResult = Object.hasOwn(envelope, "result");
  const hasError = Object.hasOwn(envelope, "error");
  if (
    envelope.protocol !== NATIVE_PROTOCOL_VERSION ||
    keys.length !== 2 ||
    hasResult === hasError
  ) {
    throw new RustCoreError(
      `invalid okf-core ${command} response: expected protocol ${NATIVE_PROTOCOL_VERSION} with exactly one of result or error`,
    );
  }

  if (hasError) {
    let errorObj: Readonly<Record<string, unknown>>;
    let kind: string;
    let message: string;
    try {
      errorObj = expectObject(envelope.error, "error");
      const errorKeys = Object.keys(errorObj);
      if (errorKeys.length !== 2 || !Object.hasOwn(errorObj, "kind") || !Object.hasOwn(errorObj, "message")) {
        throw new Error("error must contain exactly kind and message");
      }
      kind = expectString(errorObj.kind, "error.kind");
      if (!PROTOCOL_ERROR_KINDS.has(kind)) {
        throw new Error(`unknown error kind: ${kind}`);
      }
      message = expectString(errorObj.message, "error.message");
    } catch (error) {
      throw new RustCoreError(
        `invalid okf-core ${command} response: ${error instanceof Error ? error.message : String(error)}`,
      );
    }
    const mapper = options.errors?.[kind as ProtocolErrorKind];
    if (mapper !== undefined) {
      throw mapper(message);
    }
    if (kind === "request") {
      throw new Error(message);
    }
    throw new RustCoreError(message);
  }

  try {
    return expectObject(envelope.result, "result");
  } catch (error) {
    throw new RustCoreError(
      `invalid okf-core ${command} response: ${error instanceof Error ? error.message : String(error)}`,
    );
  }
}
