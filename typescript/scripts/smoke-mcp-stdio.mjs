import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import path from "node:path";
import readline from "node:readline";
import { fileURLToPath } from "node:url";

import { PROTOCOL_VERSION } from "../dist/version.js";

const EXPECTED_TOOLS = [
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
];

const suppliedCommand = process.argv[2];
const command = suppliedCommand === undefined ? process.execPath : path.resolve(suppliedCommand);
const args =
  suppliedCommand === undefined
    ? [fileURLToPath(new URL("../dist/mcp-cli.js", import.meta.url))]
    : [];

const child = spawn(command, args, { stdio: ["pipe", "pipe", "pipe"] });
const stderrChunks = [];
child.stderr.on("data", (chunk) => stderrChunks.push(chunk));

const lines = readline.createInterface({ input: child.stdout });
const pending = new Map();
/** @type {{ kind: "open" } | { kind: "closing" } | { kind: "failed", error: Error } | { kind: "closed", code: number | null, signal: NodeJS.Signals | null }} */
let session = { kind: "open" };

function stderrText() {
  return Buffer.concat(stderrChunks).toString("utf8");
}

function failAll(error) {
  if (session.kind === "failed" || session.kind === "closed") return;
  session = { kind: "failed", error };
  for (const entry of pending.values()) {
    entry.reject(error);
  }
  pending.clear();
}

const closePromise = new Promise((resolve) => {
  child.once("close", (code, signal) => {
    if (session.kind === "open") {
      failAll(
        new Error(
          `MCP server exited prematurely (code=${String(code)}, signal=${String(signal)}, stderr: ${stderrText()})`,
        ),
      );
    } else if (session.kind !== "failed") {
      session = { kind: "closed", code, signal };
    }
    resolve({ code, signal });
  });
});

child.stdin.on("error", (error) => {
  if (session.kind === "open") {
    failAll(new Error(`MCP stdin error: ${error.message} (stderr: ${stderrText()})`));
  }
});
child.once("error", (error) => failAll(error));

lines.on("line", (line) => {
  if (line.trim() === "") return;
  let message;
  try {
    message = JSON.parse(line);
  } catch (error) {
    failAll(new Error(`invalid JSON-RPC line: ${line} (${error.message})`));
    return;
  }
  if (message === null || typeof message !== "object" || Array.isArray(message)) {
    failAll(new Error(`invalid JSON-RPC message: expected object, got ${line}`));
    return;
  }
  const entry = pending.get(message.id);
  if (entry !== undefined) {
    pending.delete(message.id);
    entry.resolve(message);
  }
});

function request(id, method, params) {
  return new Promise((resolve, reject) => {
    if (session.kind === "failed") {
      reject(session.error);
      return;
    }
    if (session.kind !== "open") {
      reject(new Error(`cannot send ${method} in session state ${session.kind}`));
      return;
    }
    const timer = setTimeout(() => {
      failAll(new Error(`timed out waiting for ${method} (stderr: ${stderrText()})`));
    }, 10_000);
    timer.unref?.();
    pending.set(id, {
      resolve: (value) => {
        clearTimeout(timer);
        resolve(value);
      },
      reject: (error) => {
        clearTimeout(timer);
        reject(error);
      },
    });
    try {
      child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
    } catch (error) {
      clearTimeout(timer);
      pending.delete(id);
      reject(error);
    }
  });
}

try {
  const init = await request(1, "initialize", {
    protocolVersion: "2025-03-26",
    capabilities: {},
    clientInfo: { name: "okf-parser-smoke", version: PROTOCOL_VERSION },
  });
  assert.ok(init.result, `missing initialize result: ${JSON.stringify(init)}`);
  child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", method: "notifications/initialized" })}\n`);

  const list = await request(2, "tools/list", {});
  assert.ok(Array.isArray(list.result?.tools), `missing tools array: ${JSON.stringify(list)}`);
  const names = list.result.tools.map((tool) => tool.name).sort();
  assert.deepEqual(names, EXPECTED_TOOLS, `unexpected MCP tools: ${JSON.stringify(names)}`);

  if (session.kind === "failed") throw session.error;
  if (session.kind !== "open") {
    throw new Error(`unexpected MCP session state before close: ${session.kind}`);
  }
  session = { kind: "closing" };
  child.stdin.end();
  let shutdownTimer;
  const closed = await Promise.race([
    closePromise,
    new Promise((_, reject) => {
      shutdownTimer = setTimeout(() => {
        child.kill("SIGKILL");
        reject(new Error("MCP server did not exit cleanly after closing stdin"));
      }, 5_000);
    }),
  ]).finally(() => {
    if (shutdownTimer !== undefined) clearTimeout(shutdownTimer);
  });
  if (session.kind === "failed") throw session.error;
  assert.equal(
    closed.code,
    0,
    `MCP server exited with ${String(closed.code)} (signal=${String(closed.signal)}, stderr: ${stderrText()})`,
  );
} finally {
  lines.close();
  if (child.exitCode === null && child.signalCode === null) {
    child.kill("SIGKILL");
  }
}
