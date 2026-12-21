#!/usr/bin/env node

import { realpathSync } from "node:fs";
import { fileURLToPath } from "node:url";

import { exportDuckDb } from "./index.js";

export type CliCommand =
  | { readonly kind: "help" }
  | {
      readonly kind: "export";
      readonly root: string;
      readonly database: string;
      readonly schema: string;
      readonly overwrite: boolean;
      readonly exclude: readonly string[];
    };

function usage(): string {
  return [
    "Usage: okf-parser-ts-duckdb PATH [options]",
    "",
    "Options:",
    "  --database FILE   DuckDB file to create or update (default: okf.duckdb)",
    "  --schema NAME     Target schema (default: okf)",
    "  --overwrite       Replace existing OKF tables",
    "  --exclude GLOB    Exclude an anchored bundle-relative path; repeatable",
    "  --help            Show this help",
  ].join("\n");
}

function readOptionValue(argv: readonly string[], index: number, option: string): string {
  const value = argv[index + 1];
  if (value === undefined || value === "" || value.startsWith("--") || value === "-h") {
    throw new TypeError(`${option} requires a value`);
  }
  return value;
}

export function parseCliCommand(argv: readonly string[]): CliCommand {
  if (argv.includes("--help") || argv.includes("-h")) return { kind: "help" };
  const positional: string[] = [];
  const exclude: string[] = [];
  let database = "okf.duckdb";
  let schema = "okf";
  let overwrite = false;

  for (let index = 0; index < argv.length; index += 1) {
    const argument = argv[index];
    if (argument === undefined) continue;
    if (argument === "--overwrite") {
      overwrite = true;
      continue;
    }
    if (argument === "--database" || argument === "--schema" || argument === "--exclude") {
      const value = readOptionValue(argv, index, argument);
      index += 1;
      if (argument === "--database") database = value;
      else if (argument === "--schema") schema = value;
      else exclude.push(value);
      continue;
    }
    if (argument.startsWith("-")) throw new TypeError(`unknown option: ${argument}`);
    positional.push(argument);
  }

  if (positional.length !== 1) throw new TypeError("exactly one bundle PATH is required");
  return {
    kind: "export",
    root: positional[0] ?? "",
    database,
    schema,
    overwrite,
    exclude,
  };
}

async function main(): Promise<void> {
  const command = parseCliCommand(process.argv.slice(2));
  switch (command.kind) {
    case "help":
      process.stdout.write(`${usage()}\n`);
      return;
    case "export": {
      const report = await exportDuckDb(command.root, {
        database: command.database,
        schema: command.schema,
        overwrite: command.overwrite,
        exclude: command.exclude,
      });
      process.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
      return;
    }
  }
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
  main().catch((error: unknown) => {
    const message = error instanceof Error ? error.message : String(error);
    process.stderr.write(`${message}\n`);
    process.exitCode = 1;
  });
}
