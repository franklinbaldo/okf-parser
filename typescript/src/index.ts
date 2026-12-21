export {
  DocumentParseError,
  ExclusionFileError,
  ExclusionRules,
  OkfParserError,
  checkBundle,
  compareDiagnostics,
  conceptId,
  discoverMarkdown,
  graphBundle,
  hasMarkdownSuffix,
  inventoryBundle,
  isMarkdownFilename,
  isReservedDocument,
  iterHeadings,
  iterMarkdownLinks,
  looksLikeFrontmatterLink,
  parseDocument,
  parseDocumentContent,
  resolveLocalTarget,
  splitOptionalFrontmatter,
} from "./core.js";
export type {
  Bundle,
  CheckOptions,
  CheckReport,
  ConceptRecord,
  Diagnostic,
  FrontmatterValue,
  DigestRecord,
  GraphReport,
  InventoryOptions,
  InventoryReport,
  JsonValue,
  LinkRecord,
  LoadOptions,
  ParsedDocument,
  ReservedRecord,
  Severity,
} from "./core.js";
export {
  GitCommitMessageError,
  formatGitCommitMessage,
  parseGitCommitMessage,
  validateGitCommitMessage,
} from "./git-commit.js";
export type { GitCommitMessage } from "./git-commit.js";
export { loadBundle } from "./engine.js";
export type { EngineLoadOptions } from "./engine.js";
export { ingestDocuments } from "./ingestion.js";
export type {
  DocumentEnvelope,
  IngestionCapability,
  IngestionOptions,
} from "./ingestion.js";
export {
  formatMarkdown,
  formatPath,
  protectedBlockSignature,
  safeFormatMarkdown,
} from "./formatting.js";
export type {
  FormatOptions,
  FormatReport,
  ProtectedAttribute,
  ProtectedBlockRecord,
} from "./formatting.js";
export {
  canClassifyAs,
  canClassifyValue,
  classifyLexemes,
  isIsoDateLexeme,
  isIsoDateTimeLexeme,
} from "./lexemes.js";
export type { LexemeKind } from "./lexemes.js";
export { createMcpServer } from "./mcp.js";
export {
  SchemaCastError,
  SchemaExportError,
  SchemaNameCollisionError,
  compileBundleTypeContracts,
  compileTypeContracts,
  exportBundleJsonSchema,
  exportJsonSchema,
  exportZod,
} from "./schema.js";
export type {
  CastKind,
  ContractNode,
  DeclaredLogicalType,
  DeclaredTypesByType,
  FieldContract,
  JsonSchema,
  ScalarKind,
  SchemaOptions,
  SchemaReport,
  TypeContract,
  ZodImport,
  ZodOptions,
} from "./schema.js";
export {
  SPEC_SLUG_PLACEHOLDER,
  missingTypeSpecs,
  specRelativePath,
  typeSlug,
} from "./type-specs.js";
export { PROTOCOL_VERSION } from "./version.js";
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
  resolveEngine,
  resolveRustCore,
  runRustProcess,
  rustLoadBundle,
  rustMarkdownFactsBatch,
} from "./rust-core.js";
export type {
  EngineMode,
  EngineSelection,
  ProcessOutcome,
  ProtocolErrorKind,
  ResolvedEngine,
  RustProcessSpec,
} from "./rust-core.js";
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
