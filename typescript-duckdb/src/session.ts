import { DuckDBConnection } from "@duckdb/node-api";
import {
  type Bundle,
  type LoadOptions,
  loadBundle,
} from "@franklinbaldo/okf-parser";

import { loadDeclaredSchemas } from "./declared.js";
import {
  type AttachOptions,
  type ExportReport,
  attachBundle,
  validateSchemaName,
} from "./normalized.js";
import {
  type TypedMaterialization,
  materializeTypedBundle,
} from "./typed.js";

export interface OpenOkfSessionOptions extends LoadOptions {
  readonly schema?: string;
  readonly typedSchema?: string;
  readonly specTemplate?: string;
}

export class SessionClosedError extends Error {
  constructor(message = "OKF DuckDB session is closed") {
    super(message);
    this.name = "SessionClosedError";
  }
}

type SessionState =
  | { readonly kind: "open"; readonly connection: DuckDBConnection }
  | { readonly kind: "closed" };

export class OkfDuckDbSession {
  #state: SessionState;
  readonly bundle: Bundle;
  readonly normalized: ExportReport;
  readonly typed: TypedMaterialization;

  constructor(
    connection: DuckDBConnection,
    bundle: Bundle,
    normalized: ExportReport,
    typed: TypedMaterialization,
  ) {
    this.#state = { kind: "open", connection };
    this.bundle = bundle;
    this.normalized = normalized;
    this.typed = typed;
  }

  getConnection(): DuckDBConnection {
    if (this.#state.kind === "closed") {
      throw new SessionClosedError();
    }
    return this.#state.connection;
  }

  get connection(): DuckDBConnection {
    return this.getConnection();
  }

  close(): void {
    if (this.#state.kind === "closed") return;
    const { connection } = this.#state;
    this.#state = { kind: "closed" };
    connection.closeSync();
  }

  [Symbol.dispose](): void {
    this.close();
  }
}

export async function openOkfSession(
  root: string | URL,
  options: OpenOkfSessionOptions = {},
): Promise<OkfDuckDbSession> {
  const schema = options.schema ?? "okf";
  const typedSchema = options.typedSchema ?? "okf_types";
  validateSchemaName(schema);
  validateSchemaName(typedSchema);
  const bundle = await loadBundle(root, {
    ...(options.exclude === undefined ? {} : { exclude: options.exclude }),
    ...(options.readConcurrency === undefined ? {} : { readConcurrency: options.readConcurrency }),
    ...(options.signal === undefined ? {} : { signal: options.signal }),
    ...(options.rustCore === undefined ? {} : { rustCore: options.rustCore }),
  });
  const conceptTypes = [...new Set(bundle.concepts.map((concept) => concept.conceptType))];
  const declarations = options.specTemplate === undefined
    ? {}
    : await loadDeclaredSchemas(bundle.root, conceptTypes, options.specTemplate);
  options.signal?.throwIfAborted();
  const connection = await DuckDBConnection.create();
  try {
    const normalizedOptions: AttachOptions = { schema };
    const normalized = await attachBundle(connection, bundle, normalizedOptions);
    const typed = await materializeTypedBundle(connection, bundle, declarations, {
      schema: typedSchema,
    });
    return new OkfDuckDbSession(connection, bundle, normalized, typed);
  } catch (error) {
    try {
      connection.closeSync();
    } catch {
      // Preserve primary initialization error instead of masking it with closeSync failure.
    }
    throw error;
  }
}
