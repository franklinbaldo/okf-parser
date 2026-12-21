export {
  DocumentParseError,
  OkfParserError,
  checkBundle,
  compareDiagnostics,
  discoverMarkdown,
  graphBundle,
  inventoryBundle,
  isReservedDocument,
  loadBundle,
  parseDocument,
  parseDocumentContent,
  parseTexts,
  renderDocuments,
  validateReadConcurrency,
} from "./core.js";
export type {
  Bundle,
  CheckOptions,
  CheckReport,
  ClassificationReport,
  ConceptRecord,
  Diagnostic,
  DigestRecord,
  FrontmatterArray,
  FrontmatterObject,
  FrontmatterValue,
  GraphReport,
  InventoryOptions,
  InventoryReport,
  InventoryTypeCount,
  JsonArray,
  JsonObject,
  JsonValue,
  LinkOrigin,
  LinkRecord,
  LoadOptions,
  MarkdownFacts,
  ParsedDocument,
  ParsedTextResult,
  RenderDocumentInput,
  ReservedRecord,
  Severity,
} from "./core.js";
export { runCli } from "./cli.js";
export type { RunCliOptions } from "./cli.js";
export {
  GitCommitMessageError,
  formatGitCommitMessage,
  parseGitCommitMessage,
  validateGitCommitMessage,
} from "./git-commit.js";
export type { GitCommitMessage, GitCommitOptions } from "./git-commit.js";
export { ingestDocuments } from "./ingestion.js";
export type {
  DocumentClassification,
  DocumentEnvelope,
  IngestionCapability,
  IngestionOptions,
  InvalidDocumentEnvelope,
  ValidDocumentEnvelope,
} from "./ingestion.js";
export {
  formatMarkdown,
  formatMarkdownBatch,
  formatPath,
} from "./formatting.js";
export type {
  FormatOptions,
  FormatReport,
  FormatTextOutcome,
  SkippedDocument,
} from "./formatting.js";
export { mcpServerArgs, spawnMcpServer } from "./mcp.js";
export type {
  HttpMcpServerOptions,
  McpCommonOptions,
  McpServerOptions,
  StdioMcpServerOptions,
} from "./mcp.js";
export {
  GraphqlNameCollisionError,
  ProjectionError,
  SchemaCastError,
  SchemaExportError,
  SchemaNameCollisionError,
  SchemaReferenceError,
  compileTypeContracts,
  exportGraphql,
  exportJsonSchema,
  exportZod,
} from "./schema.js";
export type {
  GraphqlSchemaOptions,
  JsonSchema,
  RefsMode,
  SchemaOptions,
  SchemaReport,
  ZodImport,
  ZodOptions,
} from "./schema.js";
export {
  BundleExportError,
  DeclaredSchemaError,
  RelationalSchemaError,
  SpecTemplateError,
  SqlError,
  exportDuckDb,
  parseDeclaredSchema,
  parseRelationalSchema,
  sql,
  sqlResultToObjects,
} from "./duckdb.js";
export type {
  DeclaredColumn,
  DeclaredSchema,
  ExportDuckDbOptions,
  ExportDuckDbReport,
  ForeignKeyConstraint,
  KeyConstraint,
  LogicalType,
  LogicalTypeFamily,
  RelationalSchema,
  SqlColumn,
  SqlOptions,
  SqlResult,
} from "./duckdb.js";
export {
  NATIVE_PROTOCOL_VERSION,
  RustCoreError,
  callRustProtocol,
  nativePackageNameFor,
  packagedRustCore,
  requireRustCore,
  resolveRustCore,
  runRustProcess,
  rustLoadBundle,
  rustMarkdownFactsBatch,
} from "./rust-core.js";
export type {
  ProcessOutcome,
  ProtocolErrorKind,
  RustProcessSpec,
} from "./rust-core.js";
export { PROTOCOL_VERSION } from "./version.js";
import { PROTOCOL_VERSION } from "./version.js";

export const capabilityManifest = Object.freeze({
  protocol_version: PROTOCOL_VERSION,
  capabilities: Object.freeze({
    check: "stable",
    inventory: "stable",
    graph: "stable",
    ingestion: "experimental",
    schema_json: "stable",
    schema_zod: "stable",
    format: "stable",
    duckdb: "stable",
    mcp: "stable",
  }),
});
