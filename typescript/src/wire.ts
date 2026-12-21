import path from "node:path";
import { fileURLToPath } from "node:url";

export class RustCoreError extends Error {
  constructor(message: string, options?: ErrorOptions) {
    super(message, options);
    this.name = "RustCoreError";
  }
}

export function resolveRoot(rootInput: string | URL): string {
  return path.resolve(rootInput instanceof URL ? fileURLToPath(rootInput) : rootInput);
}

export function expectObject(value: unknown, label: string): Readonly<Record<string, unknown>> {
  if (value === null || typeof value !== "object" || Array.isArray(value)) {
    throw new RustCoreError(`${label} must be an object`);
  }
  return value as Readonly<Record<string, unknown>>;
}

export function expectArray(value: unknown, label: string): readonly unknown[] {
  if (!Array.isArray(value)) {
    throw new RustCoreError(`${label} must be an array`);
  }
  return value;
}

export function expectString(value: unknown, label: string): string {
  if (typeof value !== "string") {
    throw new RustCoreError(`${label} must be a string`);
  }
  return value;
}

export function expectNullableString(value: unknown, label: string): string | null {
  if (value !== null && typeof value !== "string") {
    throw new RustCoreError(`${label} must be a string or null`);
  }
  return value;
}

export function expectStringArray(value: unknown, label: string): readonly string[] {
  return Object.freeze(
    expectArray(value, label).map((item, index) => expectString(item, `${label}[${index}]`)),
  );
}

export function expectBoolean(value: unknown, label: string): boolean {
  if (typeof value !== "boolean") {
    throw new RustCoreError(`${label} must be a boolean`);
  }
  return value;
}

export function expectNonNegativeInt(value: unknown, label: string): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) {
    throw new RustCoreError(`${label} must be a non-negative integer`);
  }
  return value;
}

export function expectPositiveInt(value: unknown, label: string): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 1) {
    throw new RustCoreError(`${label} must be a positive integer`);
  }
  return value;
}

export function expectExactKeys(
  obj: Readonly<Record<string, unknown>>,
  allowed: readonly string[],
  label: string,
): void {
  const keys = Object.keys(obj);
  if (keys.length !== allowed.length || !allowed.every((key) => Object.hasOwn(obj, key))) {
    throw new RustCoreError(
      `${label} must contain exact keys [${allowed.join(", ")}], got [${keys.sort().join(", ")}]`,
    );
  }
}

export function expectSingleKey<K extends string>(
  obj: Readonly<Record<string, unknown>>,
  allowed: readonly K[],
  label: string,
): K {
  const keys = Object.keys(obj);
  if (keys.length !== 1) {
    throw new RustCoreError(
      `${label} must contain exactly one of [${allowed.join(", ")}], got [${keys.sort().join(", ")}]`,
    );
  }
  const [key] = keys;
  if (key === undefined || !(allowed as readonly string[]).includes(key)) {
    throw new RustCoreError(
      `${label} must contain exactly one of [${allowed.join(", ")}], got ${String(key)}`,
    );
  }
  return key as K;
}

export function validateGraphSummaryInvariants(
  summary: {
    readonly nodes: number;
    readonly edges: number;
    readonly weakly_connected_components: number;
    readonly strongly_connected_components: number;
    readonly directed_acyclic: boolean;
  },
  label: string,
): void {
  const {
    nodes,
    edges,
    weakly_connected_components: wcc,
    strongly_connected_components: scc,
    directed_acyclic: dag,
  } = summary;
  if (nodes === 0) {
    if (edges !== 0 || wcc !== 0 || scc !== 0 || !dag) {
      throw new RustCoreError(
        `${label}: empty graph must have edges=0, wcc=0, scc=0, and directed_acyclic=true`,
      );
    }
    return;
  }
  if (edges === 0 && (wcc !== nodes || scc !== nodes || !dag)) {
    throw new RustCoreError(
      `${label}: edge-free graph must have wcc=nodes (${nodes}), scc=nodes (${nodes}), and directed_acyclic=true`,
    );
  }
  if (!(wcc >= 1 && wcc <= scc && scc <= nodes)) {
    throw new RustCoreError(
      `${label}: non-empty graph must satisfy 1 <= wcc (${wcc}) <= scc (${scc}) <= nodes (${nodes})`,
    );
  }
  if (dag && scc !== nodes) {
    throw new RustCoreError(
      `${label}: acyclic graph must satisfy scc (${scc}) === nodes (${nodes})`,
    );
  }
  if (edges < nodes - wcc) {
    throw new RustCoreError(
      `${label}: graph with nodes=${nodes} and wcc=${wcc} requires at least ${nodes - wcc} edge(s), got ${edges}`,
    );
  }
  if (!dag && edges < nodes - wcc + 1) {
    throw new RustCoreError(
      `${label}: cyclic graph with nodes=${nodes} and wcc=${wcc} requires at least ${nodes - wcc + 1} edge(s), got ${edges}`,
    );
  }
  if (dag && edges > 0 && wcc === nodes) {
    throw new RustCoreError(
      `${label}: acyclic graph with edges=${edges} cannot have wcc (${wcc}) === nodes (${nodes})`,
    );
  }
}
