import { type ChildProcess, spawn } from "node:child_process";

import { OkfParserError } from "./core.js";
import { requireRustCore } from "./rust-core.js";

export interface McpCommonOptions {
  readonly allowWrite?: boolean;
  readonly rustCore?: string;
  readonly stdio?: "inherit" | "pipe";
  readonly env?: NodeJS.ProcessEnv;
}

export interface StdioMcpServerOptions extends McpCommonOptions {
  readonly transport?: "stdio";
  readonly host?: undefined;
  readonly port?: undefined;
  readonly allowedHosts?: undefined;
}

export interface HttpMcpServerOptions extends McpCommonOptions {
  readonly transport: "http";
  readonly host?: string;
  readonly port?: number;
  readonly allowedHosts?: readonly string[];
}

export type McpServerOptions = StdioMcpServerOptions | HttpMcpServerOptions;

export function mcpServerArgs(options: McpServerOptions = {}): readonly string[] {
  const args: string[] = ["serve"];
  if (options.allowWrite === true) {
    args.push("--allow-write");
  }
  const transport = options.transport;
  if (transport !== undefined && transport !== "stdio" && transport !== "http") {
    throw new OkfParserError(
      "OKF_MCP_OPTIONS",
      `unsupported MCP transport: ${String(transport)}`,
    );
  }
  if (transport !== "http") {
    const raw = options as {
      readonly host?: unknown;
      readonly port?: unknown;
      readonly allowedHosts?: readonly string[] | undefined;
    };
    if (
      raw.host !== undefined ||
      raw.port !== undefined ||
      raw.allowedHosts !== undefined
    ) {
      throw new OkfParserError(
        "OKF_MCP_OPTIONS",
        "host, port, and allowedHosts require transport: 'http'",
      );
    }
    if (transport === "stdio") {
      args.push("--transport", "stdio");
    }
    return Object.freeze(args);
  }

  args.push("--transport", "http");
  if (options.host !== undefined) {
    if (options.host.trim() === "") {
      throw new OkfParserError("OKF_MCP_OPTIONS", "HTTP host must not be empty");
    }
    args.push("--host", options.host);
  }
  if (options.port !== undefined) {
    if (
      typeof options.port !== "number" ||
      !Number.isSafeInteger(options.port) ||
      options.port < 0 ||
      options.port > 65_535
    ) {
      throw new OkfParserError(
        "OKF_MCP_OPTIONS",
        "HTTP port must be an integer between 0 and 65535",
      );
    }
    args.push("--port", String(options.port));
  }
  for (const allowedHost of options.allowedHosts ?? []) {
    if (allowedHost.trim() === "") {
      throw new OkfParserError("OKF_MCP_OPTIONS", "allowedHosts entries must not be empty");
    }
    args.push("--allowed-host", allowedHost);
  }
  return Object.freeze(args);
}

export function spawnMcpServer(options: McpServerOptions = {}): ChildProcess {
  const args = mcpServerArgs(options);
  const env = options.env ?? process.env;
  const executable = requireRustCore({
    ...(options.rustCore === undefined ? {} : { explicit: options.rustCore }),
    environment: env,
  });
  return spawn(executable, [...args], {
    stdio: options.stdio ?? "inherit",
    env,
  });
}
