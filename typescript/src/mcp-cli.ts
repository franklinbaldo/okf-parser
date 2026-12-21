#!/usr/bin/env node

import { isDirectEntrypoint, runCli } from "./cli.js";

if (isDirectEntrypoint(import.meta.url)) {
  runCli(["serve", ...process.argv.slice(2)]).then(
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
