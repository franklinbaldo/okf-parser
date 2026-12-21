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
let settledError = null;

function failAll(error) {
  if (settledError !== null) return;
  settledError = error;
  for (const reject of pending.values()) {
    reject(error);
  }
  pending.clear();
}

lines.on("line", (line) => {
  if (line.trim() === "") return;
  let message;
  try {
    message = JSON.parse(line);
  } catch (error) {
    failAll(new Error(`invalid JSON-RPC line: ${line} (${error.message})`));
    return;
  }
  const resolver = pending.get(message.id);
  if (resolver !== undefined) {
    pending.delete(message.id);
    resolver.resolve(message);
  }
});

child.once("error", (error) => failAll(error));

function request(id, method, params) {
  return new Promise((resolve, reject) => {
    if (settledError !== null) {
      reject(settledError);
      return;
    }
    const timer = setTimeout(() => {
      pending.delete(id);
      reject(new Error(`timed out waiting for ${method} (stderr: ${Buffer.concat(stderrChunks).toString("utf8")})`));
    }, 10_000);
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
    child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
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

  child.stdin.end();
  const exitCode = await new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      child.kill("SIGKILL");
      reject(new Error("MCP server did not exit cleanly after closing stdin"));
    }, 5_000);
    child.once("close", (code) => {
      clearTimeout(timer);
      resolve(code);
    });
  });
  assert.equal(
    exitCode,
    0,
    `MCP server exited with ${String(exitCode)} (stderr: ${Buffer.concat(stderrChunks).toString("utf8")})`,
  );
} finally {
  lines.close();
  if (child.exitCode === null && child.signalCode === null) {
    child.kill("SIGKILL");
  }
}
