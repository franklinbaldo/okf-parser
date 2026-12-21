import { type ChildProcess, spawn } from "node:child_process";

import { requireRustCore } from "./rust-core.js";

export interface McpServerOptions {
  readonly allowWrite?: boolean;
  readonly transport?: "stdio" | "http";
  readonly host?: string;
  readonly port?: number;
  readonly allowedHosts?: readonly string[];
  readonly rustCore?: string;
  readonly stdio?: "inherit" | "pipe";
  readonly env?: NodeJS.ProcessEnv;
}

export function mcpServerArgs(options: McpServerOptions = {}): readonly string[] {
  const args: string[] = ["serve"];
  if (options.allowWrite === true) {
    args.push("--allow-write");
  }
  if (options.transport !== undefined) {
    args.push("--transport", options.transport);
  }
  if (options.host !== undefined) {
    args.push("--host", options.host);
  }
  if (options.port !== undefined) {
    args.push("--port", String(options.port));
  }
  for (const allowedHost of options.allowedHosts ?? []) {
    args.push("--allowed-host", allowedHost);
  }
  return Object.freeze(args);
}

export function spawnMcpServer(options: McpServerOptions = {}): ChildProcess {
  const env = options.env ?? process.env;
  const executable = requireRustCore({
    ...(options.rustCore === undefined ? {} : { explicit: options.rustCore }),
    environment: env,
  });
  return spawn(executable, [...mcpServerArgs(options)], {
    stdio: options.stdio ?? "inherit",
    env,
  });
}
