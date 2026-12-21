import { existsSync } from "node:fs";
import path from "node:path";

export function ensureTestRustCore(): string {
  const configured = process.env.OKF_CORE?.trim() || process.env.OKF_CORE_TEST_BIN?.trim();
  const candidate =
    configured || path.resolve(import.meta.dirname, "../../target/release/okf-parser");
  if (!existsSync(candidate)) {
    throw new Error(
      `Rust core test binary not found at ${candidate}; set OKF_CORE or build target/release/okf-parser`,
    );
  }
  if (!process.env.OKF_CORE?.trim()) {
    process.env.OKF_CORE = candidate;
  }
  return candidate;
}
