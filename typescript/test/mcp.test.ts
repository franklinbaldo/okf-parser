import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import readline from "node:readline";

import { expect, test } from "vitest";

import { mcpServerArgs, spawnMcpServer } from "../src/mcp.js";
import { ensureTestRustCore } from "./test-env.js";

const rustCore = ensureTestRustCore();

interface JsonRpcResponse {
  readonly id?: number;
  readonly result?: Record<string, unknown>;
  readonly error?: Record<string, unknown>;
}

async function talkToMcp(
  options: { readonly allowWrite?: boolean },
  callback: (send: (method: string, params: unknown) => Promise<JsonRpcResponse>) => Promise<void>,
): Promise<void> {
  const child = spawnMcpServer({ ...options, rustCore, stdio: "pipe" });
  const lines = readline.createInterface({ input: child.stdout! });
  const pending = new Map<number, (msg: JsonRpcResponse) => void>();
  let nextId = 1;

  lines.on("line", (line) => {
    if (line.trim() === "") return;
    const message = JSON.parse(line) as JsonRpcResponse;
    if (message.id !== undefined) {
      const resolve = pending.get(message.id);
      if (resolve !== undefined) {
        pending.delete(message.id);
        resolve(message);
      }
    }
  });

  const send = (method: string, params: unknown): Promise<JsonRpcResponse> =>
    new Promise((resolve) => {
      const id = nextId++;
      pending.set(id, resolve);
      child.stdin!.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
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
    child.stdin!.end();
    await new Promise<void>((resolve) => child.once("close", () => resolve()));
  } finally {
    lines.close();
    if (child.exitCode === null && child.signalCode === null) {
      child.kill("SIGKILL");
    }
  }
}

test("mcpServerArgs builds serve flags deterministically", () => {
  expect(mcpServerArgs()).toEqual(["serve"]);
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
