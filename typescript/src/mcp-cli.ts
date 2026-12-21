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

const onSigint = (): void => {
  void shutdown(130);
};
const onSigterm = (): void => {
  void shutdown(143);
};

function detachSignals(): void {
  process.off("SIGINT", onSigint);
  process.off("SIGTERM", onSigterm);
}

function shutdown(exitCode: number): Promise<void> {
  detachSignals();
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

process.once("SIGINT", onSigint);
process.once("SIGTERM", onSigterm);

server.connect(new StdioServerTransport()).then(
  () => {
    if (lifecycle.kind === "connecting") {
      lifecycle = { kind: "running" };
      return;
    }
    void server.close().catch((error: unknown) => {
      const message = error instanceof Error ? error.stack ?? error.message : String(error);
      process.stderr.write(`${message}\n`);
      process.exitCode = 1;
    });
  },
  (error: unknown) => {
    const message = error instanceof Error ? error.stack ?? error.message : String(error);
    process.stderr.write(`${message}\n`);
    process.exitCode = 1;
    void shutdown(1);
  },
);
