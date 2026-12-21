#!/usr/bin/env node

import { spawn } from "node:child_process";
import { realpathSync } from "node:fs";
import os from "node:os";
import { fileURLToPath } from "node:url";

import { requireRustCore } from "./rust-core.js";
import { RustCoreError } from "./wire.js";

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
    let phase: "running" | "settled" = "running";

    const forwardSignal = (signal: NodeJS.Signals): void => {
      if (phase !== "running") return;
      try {
        child.kill(signal);
      } catch {
        // Child may already have exited.
      }
    };
    const forwardSigint = (): void => forwardSignal("SIGINT");
    const forwardSigterm = (): void => forwardSignal("SIGTERM");

    let onError: ((error: Error) => void) | undefined;
    let onClose: ((code: number | null, signal: NodeJS.Signals | null) => void) | undefined;

    const cleanup = (): void => {
      process.off("SIGINT", forwardSigint);
      process.off("SIGTERM", forwardSigterm);
      if (onError !== undefined) child.off("error", onError);
      if (onClose !== undefined) child.off("close", onClose);
    };

    const settle = (outcome: () => void): void => {
      if (phase === "settled") return;
      phase = "settled";
      cleanup();
      outcome();
    };

    onError = (error: Error): void => {
      settle(() => reject(error));
    };

    onClose = (code: number | null, signal: NodeJS.Signals | null): void => {
      settle(() => {
        if (code !== null) {
          resolve(code);
          return;
        }
        if (signal !== null) {
          const signo = (os.constants.signals as Readonly<Record<string, number>>)[signal];
          resolve(typeof signo === "number" ? 128 + signo : 128);
          return;
        }
        reject(new RustCoreError("okf-core closed without exit code or signal"));
      });
    };

    process.on("SIGINT", forwardSigint);
    process.on("SIGTERM", forwardSigterm);
    child.once("error", onError);
    child.once("close", onClose);
  });
}

export function isDirectEntrypoint(moduleUrl: string): boolean {
  const entry = process.argv[1];
  if (entry === undefined || entry === "") return false;
  try {
    return realpathSync(entry) === realpathSync(fileURLToPath(moduleUrl));
  } catch {
    return false;
  }
}

if (isDirectEntrypoint(import.meta.url)) {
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
