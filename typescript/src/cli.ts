#!/usr/bin/env node

import { realpathSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

import {
  OkfParserError,
  checkBundle,
  exportJsonSchema,
  exportZod,
  formatPath,
  graphBundle,
  inventoryBundle,
} from "./index.js";

const USAGE = `Usage:
  okf-parser-ts check PATH [--exclude PATTERN ...] [--require-spec TEMPLATE] [--normative-spec] [--classify]
  okf-parser-ts inventory PATH [--exclude PATTERN ...] [--digests]
  okf-parser-ts graph PATH [--exclude PATTERN ...]
  okf-parser-ts schema PATH [--format json|zod] [--infer-types] [--cast FIELD=TYPE ...]
  okf-parser-ts format PATH [--write] [--exclude PATTERN ...]

Options:
  --exclude PATTERN   Exclude an anchored bundle-relative glob (repeatable)
  --require-spec T    Require a specification document per type, e.g. ".okf/specs/{slug}.md"
  --normative-spec    Report a missing specification document as an error
  --classify          Explain concept/reserved/ignored/invalid bundle membership
  --digests           Include deterministic source/parsed digest rows in inventory
  --infer-types       Infer scalar types from all observed values
  --cast FIELD=TYPE   Apply one strict explicit scalar cast (repeatable)
  --format FORMAT     Schema format: json or zod
  --zod-import MODE   Zod import target: zod or astro
  --write             Rewrite files; without it, format only checks
  --help              Show this help
`;

export type CliCommand =
  | { readonly kind: "help" }
  | {
      readonly kind: "check";
      readonly root: string;
      readonly exclude: readonly string[];
      readonly requireSpec?: string;
      readonly normativeSpec: boolean;
      readonly classify: boolean;
    }
  | {
      readonly kind: "inventory";
      readonly root: string;
      readonly exclude: readonly string[];
      readonly digests: boolean;
    }
  | {
      readonly kind: "graph";
      readonly root: string;
      readonly exclude: readonly string[];
    }
  | {
      readonly kind: "schema";
      readonly root: string;
      readonly exclude: readonly string[];
      readonly inferTypes: boolean;
      readonly casts: readonly string[];
      readonly target:
        | { readonly format: "json" }
        | { readonly format: "zod"; readonly zodImport: "zod" | "astro" };
    }
  | {
      readonly kind: "format";
      readonly root: string;
      readonly exclude: readonly string[];
      readonly write: boolean;
    };

function rejectDisallowedOptions(
  command: string,
  values: Readonly<Record<string, unknown>>,
  allowed: ReadonlySet<string>,
): void {
  for (const [key, value] of Object.entries(values)) {
    if (value !== undefined && !allowed.has(key)) {
      throw new OkfParserError(
        "OKF_CLI_USAGE",
        `option --${key} is not valid for command ${command}\n\n${USAGE.trimEnd()}`,
      );
    }
  }
}

export function parseCliCommand(argv: readonly string[]): CliCommand {
  let parsed;
  try {
    parsed = parseArgs({
      args: [...argv],
      allowPositionals: true,
      strict: true,
      options: {
        exclude: { type: "string", multiple: true },
        "require-spec": { type: "string" },
        "normative-spec": { type: "boolean" },
        classify: { type: "boolean" },
        digests: { type: "boolean" },
        "infer-types": { type: "boolean" },
        cast: { type: "string", multiple: true },
        format: { type: "string" },
        "zod-import": { type: "string" },
        write: { type: "boolean" },
        help: { type: "boolean", short: "h" },
      },
    });
  } catch (error) {
    if (error instanceof TypeError) {
      throw new OkfParserError("OKF_CLI_USAGE", `${error.message}\n\n${USAGE.trimEnd()}`);
    }
    throw error;
  }
  if (parsed.values.help === true) {
    return { kind: "help" };
  }
  const [command, root, ...extra] = parsed.positionals;
  if (command === undefined || root === undefined || extra.length > 0) {
    throw new OkfParserError("OKF_CLI_USAGE", USAGE.trimEnd());
  }
  if (root.trim() === "") {
    throw new OkfParserError("OKF_CLI_USAGE", `bundle PATH must not be blank\n\n${USAGE.trimEnd()}`);
  }

  const exclude = parsed.values.exclude ?? [];
  switch (command) {
    case "check": {
      rejectDisallowedOptions(
        command,
        parsed.values,
        new Set(["exclude", "require-spec", "normative-spec", "classify"]),
      );
      const requireSpec = parsed.values["require-spec"];
      if (requireSpec !== undefined && requireSpec.trim() === "") {
        throw new OkfParserError("OKF_CLI_USAGE", "--require-spec must not be blank");
      }
      const normativeSpec = parsed.values["normative-spec"] ?? false;
      if (normativeSpec && requireSpec === undefined) {
        throw new OkfParserError("OKF_CLI_USAGE", "--normative-spec requires --require-spec");
      }
      return {
        kind: "check",
        root,
        exclude,
        ...(requireSpec === undefined ? {} : { requireSpec }),
        normativeSpec,
        classify: parsed.values.classify ?? false,
      };
    }
    case "inventory": {
      rejectDisallowedOptions(command, parsed.values, new Set(["exclude", "digests"]));
      return {
        kind: "inventory",
        root,
        exclude,
        digests: parsed.values.digests ?? false,
      };
    }
    case "graph": {
      rejectDisallowedOptions(command, parsed.values, new Set(["exclude"]));
      return { kind: "graph", root, exclude };
    }
    case "schema": {
      rejectDisallowedOptions(
        command,
        parsed.values,
        new Set(["exclude", "infer-types", "cast", "format", "zod-import"]),
      );
      const format = parsed.values.format ?? "json";
      const inferTypes = parsed.values["infer-types"] ?? false;
      const casts = parsed.values.cast ?? [];
      if (format === "zod") {
        const zodImport = parsed.values["zod-import"] ?? "zod";
        if (zodImport !== "zod" && zodImport !== "astro") {
          throw new OkfParserError("OKF_CLI_USAGE", "--zod-import must be zod or astro");
        }
        return {
          kind: "schema",
          root,
          exclude,
          inferTypes,
          casts,
          target: { format: "zod", zodImport },
        };
      }
      if (format !== "json") {
        throw new OkfParserError("OKF_CLI_USAGE", "--format must be json or zod");
      }
      if (parsed.values["zod-import"] !== undefined) {
        throw new OkfParserError("OKF_CLI_USAGE", "--zod-import requires --format zod");
      }
      return {
        kind: "schema",
        root,
        exclude,
        inferTypes,
        casts,
        target: { format: "json" },
      };
    }
    case "format": {
      rejectDisallowedOptions(command, parsed.values, new Set(["exclude", "write"]));
      return {
        kind: "format",
        root,
        exclude,
        write: parsed.values.write ?? false,
      };
    }
    default:
      throw new OkfParserError("OKF_CLI_USAGE", `unknown command: ${command}\n\n${USAGE.trimEnd()}`);
  }
}

function writeJson(value: unknown): void {
  process.stdout.write(`${JSON.stringify(value, null, 2)}\n`);
}

async function main(argv: readonly string[]): Promise<number> {
  const command = parseCliCommand(argv);
  switch (command.kind) {
    case "help":
      process.stdout.write(USAGE);
      return 0;
    case "check": {
      const report = await checkBundle(command.root, {
        exclude: command.exclude,
        ...(command.requireSpec === undefined ? {} : { requireSpec: command.requireSpec }),
        normativeSpec: command.normativeSpec,
        classify: command.classify,
      });
      writeJson(report);
      return report.conformant ? 0 : 1;
    }
    case "inventory":
      writeJson(
        await inventoryBundle(command.root, {
          exclude: command.exclude,
          digests: command.digests,
        }),
      );
      return 0;
    case "graph":
      writeJson(await graphBundle(command.root, { exclude: command.exclude }));
      return 0;
    case "schema": {
      const schemaOptions = {
        exclude: command.exclude,
        inferTypes: command.inferTypes,
        casts: command.casts,
      };
      if (command.target.format === "zod") {
        process.stdout.write(
          await exportZod(command.root, {
            ...schemaOptions,
            zodImport: command.target.zodImport,
          }),
        );
        return 0;
      }
      writeJson(await exportJsonSchema(command.root, schemaOptions));
      return 0;
    }
    case "format": {
      const report = await formatPath(command.root, {
        exclude: command.exclude,
        write: command.write,
      });
      writeJson(report);
      return report.succeeded ? 0 : 1;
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
  main(process.argv.slice(2)).then(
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
