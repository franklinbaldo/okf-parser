import { expect, test } from "vitest";

import { parseCliCommand } from "../src/cli.js";
import { OkfParserError } from "../src/index.js";

test("parses command-specific discriminated CliCommand options", () => {
  expect(parseCliCommand(["--help"])).toEqual({ kind: "help" });
  expect(
    parseCliCommand(["check", "./bundle", "--require-spec", ".okf/specs/{slug}.md", "--normative-spec", "--classify"]),
  ).toEqual({
    kind: "check",
    root: "./bundle",
    exclude: [],
    requireSpec: ".okf/specs/{slug}.md",
    normativeSpec: true,
    classify: true,
  });
  expect(
    parseCliCommand(["schema", "./bundle", "--format", "zod", "--zod-import", "astro", "--infer-types"]),
  ).toEqual({
    kind: "schema",
    root: "./bundle",
    exclude: [],
    inferTypes: true,
    casts: [],
    target: { format: "zod", zodImport: "astro" },
  });
  expect(parseCliCommand(["format", "./bundle", "--write"])).toEqual({
    kind: "format",
    root: "./bundle",
    exclude: [],
    write: true,
  });
});

test("rejects mismatched or invalid coupled CLI flags", () => {
  expect(() => parseCliCommand(["check", "./bundle", "--normative-spec"])).toThrow(OkfParserError);
  expect(() => parseCliCommand(["schema", "./bundle", "--format", "json", "--zod-import", "astro"])).toThrow(
    OkfParserError,
  );
  expect(() => parseCliCommand(["graph", "./bundle", "--write"])).toThrow(OkfParserError);
  expect(() => parseCliCommand(["check", "./bundle", "--nope"])).toThrow(OkfParserError);
  expect(() => parseCliCommand(["check", "   "])).toThrow(OkfParserError);
  expect(() => parseCliCommand(["check", "./bundle", "--require-spec", "   "])).toThrow(
    OkfParserError,
  );
});
