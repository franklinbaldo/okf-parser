import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import readline from "node:readline";

import { expect, test } from "vitest";

import { OkfParserError } from "../src/core.js";
import { mcpServerArgs, spawnMcpServer, type McpServerOptions } from "../src/mcp.js";
import { ensureTestRustCore } from "./test-env.js";

const rustCore = ensureTestRustCore();

interface JsonRpcResponse {
  readonly id?: number;
  readonly result?: Record<string, unknown>;
  readonly error?: Record<string, unknown>;
}

type SessionState =
  | { readonly kind: "open" }
  | { readonly kind: "closing" }
  | { readonly kind: "failed"; readonly error: Error }
  | { readonly kind: "closed"; readonly code: number | null; readonly signal: NodeJS.Signals | null };

async function talkToMcp(
  options: { readonly allowWrite?: boolean },
  callback: (send: (method: string, params: unknown) => Promise<JsonRpcResponse>) => Promise<void>,
): Promise<void> {
  const child = spawnMcpServer({ ...options, rustCore, stdio: "pipe" });
  const lines = readline.createInterface({ input: child.stdout! });
  const pending = new Map<
    number,
    {
      readonly resolve: (msg: JsonRpcResponse) => void;
      readonly reject: (err: Error) => void;
    }
  >();
  let nextId = 1;
  let session: SessionState = { kind: "open" };

  const failAll = (error: Error): void => {
    if (session.kind === "failed" || session.kind === "closed") return;
    session = { kind: "failed", error };
    for (const entry of pending.values()) {
      entry.reject(error);
    }
    pending.clear();
  };

  const closePromise = new Promise<{
    readonly code: number | null;
    readonly signal: NodeJS.Signals | null;
  }>((resolve) => {
    child.once("close", (code, signal) => {
      if (session.kind === "open") {
        failAll(new Error(`MCP server exited prematurely (code=${String(code)}, signal=${String(signal)})`));
      } else if (session.kind !== "failed") {
        session = { kind: "closed", code, signal };
      }
      resolve({ code, signal });
    });
  });

  child.stdin!.on("error", (error) => {
    if (session.kind === "open") {
      failAll(error);
    }
  });
  child.once("error", (error) => failAll(error));

  lines.on("line", (line) => {
    if (line.trim() === "") return;
    let parsed: unknown;
    try {
      parsed = JSON.parse(line);
    } catch (error) {
      failAll(error instanceof Error ? error : new Error(String(error)));
      return;
    }
    if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
      failAll(new Error(`invalid JSON-RPC message: expected object, got ${line}`));
      return;
    }
    const message = parsed as JsonRpcResponse;
    if (message.id !== undefined) {
      const entry = pending.get(message.id);
      if (entry !== undefined) {
        pending.delete(message.id);
        entry.resolve(message);
      }
    }
  });

  const send = (method: string, params: unknown): Promise<JsonRpcResponse> =>
    new Promise((resolve, reject) => {
      if (session.kind === "failed") {
        reject(session.error);
        return;
      }
      if (session.kind !== "open") {
        reject(new Error(`cannot send ${method} in session state ${session.kind}`));
        return;
      }
      const id = nextId++;
      const timer = setTimeout(() => {
        failAll(new Error(`timed out waiting for ${method}`));
      }, 10_000);
      timer.unref?.();
      pending.set(id, {
        resolve: (msg) => {
          clearTimeout(timer);
          resolve(msg);
        },
        reject: (err) => {
          clearTimeout(timer);
          reject(err);
        },
      });
      try {
        child.stdin!.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
      } catch (error) {
        clearTimeout(timer);
        pending.delete(id);
        reject(error instanceof Error ? error : new Error(String(error)));
      }
    });

  try {
    const init = await send("initialize", {
      protocolVersion: "2025-03-26",
      capabilities: {},
      clientInfo: { name: "vitest-mcp", version: "0.49.0" },
    });
    expect(init.result).toBeDefined();
    child.stdin!.write(`${JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" })}\n`);
    await callback(send);
    const currentSession = (): SessionState => session;
    const beforeClose = currentSession();
    if (beforeClose.kind === "failed") throw beforeClose.error;
    if (beforeClose.kind !== "open") {
      throw new Error(`unexpected MCP session state before close: ${beforeClose.kind}`);
    }
    session = { kind: "closing" };
    child.stdin!.end();
    let shutdownTimer: ReturnType<typeof setTimeout> | undefined;
    await Promise.race([
      closePromise,
      new Promise<never>((_resolve, reject) => {
        shutdownTimer = setTimeout(() => {
          child.kill("SIGKILL");
          reject(new Error("MCP server did not exit cleanly after closing stdin"));
        }, 5_000);
      }),
    ]).finally(() => {
      if (shutdownTimer !== undefined) clearTimeout(shutdownTimer);
    });
    const afterClose = currentSession();
    if (afterClose.kind === "failed") throw afterClose.error;
  } finally {
    lines.close();
    if (child.exitCode === null && child.signalCode === null) {
      child.kill("SIGKILL");
    }
  }
}

test("mcpServerArgs builds serve flags deterministically and rejects illegal option combinations", () => {
  expect(mcpServerArgs()).toEqual(["serve"]);
  expect(mcpServerArgs({ transport: "stdio" })).toEqual(["serve", "--transport", "stdio"]);
  expect(
    mcpServerArgs({
      allowWrite: true,
      transport: "http",
      host: "127.0.0.1",
      port: 8080,
      allowedHosts: ["localhost", "example.com"],
    }),
  ).toEqual([
    "serve",
    "--allow-write",
    "--transport",
    "http",
    "--host",
    "127.0.0.1",
    "--port",
    "8080",
    "--allowed-host",
    "localhost",
    "--allowed-host",
    "example.com",
  ]);

  const invalidCases: readonly unknown[] = [
    { host: "127.0.0.1" },
    { transport: "stdio", port: 8080 },
    { transport: "stdio", allowedHosts: [] },
    { transport: "stdio", allowedHosts: ["example.com"] },
    { transport: "http", port: -1 },
    { transport: "http", port: 70_000 },
    { transport: "http", port: 1.5 },
    { transport: "http", host: "   " },
    { transport: "http", allowedHosts: [""] },
    { transport: "ws" },
  ];
  for (const options of invalidCases) {
    expect(() => mcpServerArgs(options as McpServerOptions)).toThrow(OkfParserError);
  }
});

test("importing mcp-cli does not spawn a server or mutate process.exitCode", async () => {
  const before = process.exitCode;
  await import("../src/mcp-cli.js");
  expect(process.exitCode).toBe(before);
});

test("spawnMcpServer launches okf-core serve with 10 read-only tools and handles check", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "okf-mcp-ts-"));
  try {
    await writeFile(path.join(root, "note.md"), "---\ntype: Note\n---\n# Note\n", "utf8");
    await talkToMcp({}, async (send) => {
      const list = await send("tools/list", {});
      const names = ((list.result?.tools as readonly { readonly name: string }[]) ?? [])
        .map((tool) => tool.name)
        .sort();
      expect(names).toEqual([
        "apply_preview",
        "check",
        "format_check",
        "graph",
        "import_preview",
        "init_preview",
        "inventory",
        "schema",
        "search",
        "sql",
      ]);

      const check = await send("tools/call", { name: "check", arguments: { path: root } });
      expect(check.result?.isError).not.toBe(true);
      expect(check.result?.structuredContent).toMatchObject({
        conformant: true,
        concept_count: 1,
      });
    });
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("spawnMcpServer exposes 15 tools when allowWrite is true", async () => {
  await talkToMcp({ allowWrite: true }, async (send) => {
    const list = await send("tools/list", {});
    const tools = (list.result?.tools as readonly { readonly name: string }[]) ?? [];
    expect(tools).toHaveLength(15);
  });
});
