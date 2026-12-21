#!/usr/bin/env node

import { spawn } from "node:child_process";
import { realpathSync } from "node:fs";
import { fileURLToPath } from "node:url";

import { requireRustCore } from "./rust-core.js";

export interface RunCliOptions {
  readonly rustCore?: string;
  readonly env?: NodeJS.ProcessEnv;
}

export async function runCli(
  argv: readonly string[],
  options: RunCliOptions = {},
): Promise<number> {
  const env = options.env ?? process.env;
  const executable = requireRustCore({
    ...(options.rustCore === undefined ? {} : { explicit: options.rustCore }),
    environment: env,
  });

  return new Promise<number>((resolve, reject) => {
    const child = spawn(executable, [...argv], { stdio: "inherit", env });
    const forwardSigint = (): void => {
      try {
        child.kill("SIGINT");
      } catch {
        // Child may already have exited.
      }
    };
    const forwardSigterm = (): void => {
      try {
        child.kill("SIGTERM");
      } catch {
        // Child may already have exited.
      }
    };
    const cleanup = (): void => {
      process.off("SIGINT", forwardSigint);
      process.off("SIGTERM", forwardSigterm);
    };

    process.once("SIGINT", forwardSigint);
    process.once("SIGTERM", forwardSigterm);

    child.once("error", (error) => {
      cleanup();
      reject(error);
    });
    child.once("close", (code, signal) => {
      cleanup();
      resolve(code ?? (signal !== null ? 128 : 1));
    });
  });
}

function isDirectEntrypoint(): boolean {
  const entry = process.argv[1];
  if (entry === undefined || entry === "") return false;
  try {
    return realpathSync(entry) === realpathSync(fileURLToPath(import.meta.url));
  } catch {
    return false;
  }
}

if (isDirectEntrypoint()) {
  runCli(process.argv.slice(2)).then(
    (status) => {
      process.exitCode = status;
    },
    (error: unknown) => {
      const message = error instanceof Error ? error.message : String(error);
      process.stderr.write(`${message}\n`);
      process.exitCode = 2;
    },
  );
}
