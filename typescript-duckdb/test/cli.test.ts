import { expect, test } from "vitest";

import { parseCliCommand } from "../src/cli.js";

test("parses valid export and help CLI commands", () => {
  expect(parseCliCommand(["--help"])).toEqual({ kind: "help" });
  expect(
    parseCliCommand(["./bundle", "--database", "out.duckdb", "--schema", "custom", "--overwrite", "--exclude", "drafts/**"]),
  ).toEqual({
    kind: "export",
    root: "./bundle",
    database: "out.duckdb",
    schema: "custom",
    overwrite: true,
    exclude: ["drafts/**"],
  });
});

test("rejects missing option values such as --database --schema without consuming next flag", () => {
  expect(() => parseCliCommand(["./bundle", "--database", "--schema", "okf"])).toThrow(
    "--database requires a value",
  );
  expect(() => parseCliCommand(["./bundle", "--schema", "--overwrite"])).toThrow(
    "--schema requires a value",
  );
});

test("supports = syntax, -- terminator, non-help option values, and validates schema", () => {
  expect(parseCliCommand(["--database=out.duckdb", "--schema=custom", "--", "-bundle"])).toEqual({
    kind: "export",
    root: "-bundle",
    database: "out.duckdb",
    schema: "custom",
    overwrite: false,
    exclude: [],
  });
  expect(() => parseCliCommand(["./bundle", "--database", "-h"])).toThrow(
    "--database requires a value",
  );
  expect(() => parseCliCommand(["./bundle", "--schema", "bad-name"])).toThrow(
    "invalid DuckDB schema name",
  );
});
