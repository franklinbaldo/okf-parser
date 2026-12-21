#!/usr/bin/env node

import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";

import { createMcpServer } from "./mcp.js";

type ServerLifecycle =
  | { readonly kind: "connecting" }
  | { readonly kind: "running" }
  | { readonly kind: "closing"; readonly promise: Promise<void> }
  | { readonly kind: "stopped" };

const server = createMcpServer();
let lifecycle: ServerLifecycle = { kind: "connecting" };

function shutdown(exitCode: number): Promise<void> {
  switch (lifecycle.kind) {
    case "stopped":
      return Promise.resolve();
    case "closing":
      return lifecycle.promise;
    case "connecting":
    case "running": {
      const promise = server
        .close()
        .catch((error: unknown) => {
          const message = error instanceof Error ? error.stack ?? error.message : String(error);
          process.stderr.write(`${message}\n`);
          process.exitCode = 1;
        })
        .finally(() => {
          lifecycle = { kind: "stopped" };
          if (process.exitCode === undefined) process.exitCode = exitCode;
        });
      lifecycle = { kind: "closing", promise };
      return promise;
    }
  }
}

process.once("SIGINT", () => {
  void shutdown(130);
});
process.once("SIGTERM", () => {
  void shutdown(143);
});

server.connect(new StdioServerTransport()).then(
  () => {
    if (lifecycle.kind === "connecting") {
      lifecycle = { kind: "running" };
    }
  },
  (error: unknown) => {
    const message = error instanceof Error ? error.stack ?? error.message : String(error);
    process.stderr.write(`${message}\n`);
    process.exitCode = 1;
    void shutdown(1);
  },
);
