import { loadBundleWithSelection, validateReadConcurrency } from "./core.js";
import type { Bundle, LoadOptions } from "./core.js";
import { engineSelectionFromOptions } from "./rust-core.js";
import type { EngineMode, EngineSelection, ResolvedEngine } from "./rust-core.js";

export type { EngineMode, EngineSelection, ResolvedEngine };

export interface EngineLoadOptions extends Omit<LoadOptions, "rustCore"> {
  readonly engine?: EngineMode;
  readonly rustCore?: string;
}

export async function loadBundle(
  rootInput: string | URL,
  options: EngineLoadOptions = {},
): Promise<Bundle> {
  const readConcurrency = validateReadConcurrency(options.readConcurrency);
  const { engine, rustCore, ...loadOptions } = options;
  const selection = engineSelectionFromOptions({
    ...(engine === undefined ? {} : { engine }),
    ...(rustCore === undefined ? {} : { explicit: rustCore }),
  });
  return loadBundleWithSelection(rootInput, selection, { ...loadOptions, readConcurrency });
}
