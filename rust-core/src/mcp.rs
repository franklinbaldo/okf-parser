//! `okf-parser serve`: the effect-aware MCP server (RFC 0008, RFC 0024).
//!
//! The protocol, the tool schemas and the effect annotations live here, and
//! every tool is answered by the binary itself. Only `schema --format
//! pydantic` calls into the Python shell, to render Python source.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ServerHandler, ServiceExt, schemars, tool, tool_handler, tool_router};
use serde::{Deserialize, Serialize};

use okf_db::export::ExportOptions;
use okf_db::import::{ExistingPolicy, ImportError, ImportMode, ImportReport, TypedImportRequest};
use okf_db::query::QueryOptions;
use okf_db::schema::RefsMode;
use okf_engine::search::{Detail, Mode, SearchOutput, SearchRequest};

use crate::commands;

const INSTRUCTIONS_READ_ONLY: &str = "Deterministic OKF inspection and preview tools. Explicit commit tools \
are available only when the server is launched with --allow-write. Tool annotations describe \
maximum effects and are hints, not authorization.";

const INSTRUCTIONS_ALLOW_WRITE: &str = "Deterministic OKF inspection, preview, and explicit commit \
tools. Tool annotations describe maximum effects and are hints, not authorization.";

/// Tools that commit changes; registered only under `--allow-write`.
#[cfg(test)]
pub const WRITE_TOOLS: [&str; 5] = [
    "format_write",
    "apply_write",
    "init_write",
    "import_write",
    "duckdb_export",
];

/// Tool capability profile exposed by the MCP server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerProfile {
    ReadOnly,
    AllowWrite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum Transport {
    Stdio,
    Http,
}

/// Validated HTTP bind host (IP literal without brackets, or hostname).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BindHost {
    Ip(IpAddr),
    Hostname(String),
}

impl BindHost {
    pub const fn localhost_ipv4() -> Self {
        Self::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST))
    }

    pub fn parse(raw: &str) -> Result<Self, &'static str> {
        if raw.is_empty() || raw.chars().any(char::is_whitespace) {
            return Err("HTTP bind host must not be empty or contain whitespace");
        }
        if let Some(inner) = raw
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            return inner
                .parse::<Ipv6Addr>()
                .map(|ip| Self::Ip(IpAddr::V6(ip)))
                .map_err(|_| "invalid bracketed IPv6 bind host");
        }
        if raw.contains('[') || raw.contains(']') {
            return Err("invalid brackets in HTTP bind host");
        }
        if let Ok(ip) = raw.parse::<IpAddr>() {
            return Ok(Self::Ip(ip));
        }
        if raw.contains(':') {
            return Err("HTTP bind host must not include a port (use --port)");
        }
        Ok(Self::Hostname(raw.to_owned()))
    }

    pub fn concrete_host_header(&self) -> Option<String> {
        match self {
            Self::Ip(ip) if ip.is_unspecified() => None,
            Self::Ip(IpAddr::V4(ip)) => Some(ip.to_string()),
            Self::Ip(IpAddr::V6(ip)) => Some(format!("[{ip}]")),
            Self::Hostname(name) => Some(name.clone()),
        }
    }
}

/// Preserves whether an optional MCP argument with a default was explicitly passed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ArgPresence<T> {
    #[default]
    Omitted,
    Explicit(T),
}

impl<T> ArgPresence<T> {
    pub fn into_option(self) -> Option<T> {
        match self {
            Self::Omitted => None,
            Self::Explicit(value) => Some(value),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for ArgPresence<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        T::deserialize(deserializer).map(Self::Explicit)
    }
}

impl<T: Default + Serialize> Serialize for ArgPresence<T> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Omitted => T::default().serialize(serializer),
            Self::Explicit(value) => value.serialize(serializer),
        }
    }
}

impl<T: schemars::JsonSchema> schemars::JsonSchema for ArgPresence<T> {
    fn inline_schema() -> bool {
        T::inline_schema()
    }

    fn schema_name() -> std::borrow::Cow<'static, str> {
        T::schema_name()
    }

    fn schema_id() -> std::borrow::Cow<'static, str> {
        T::schema_id()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        T::json_schema(generator)
    }
}

/// Transport configuration for serving the MCP server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportConfig {
    Stdio,
    Http {
        host: BindHost,
        port: u16,
        allowed_hosts: Vec<String>,
    },
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PathArgs {
    path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exclude: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckArgs {
    path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exclude: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    require_spec: Option<String>,
    #[serde(default)]
    normative_spec: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relational_schema: Option<PathBuf>,
    #[serde(default)]
    classify: bool,
}

/// At most this many passages answer a `search` call.
const SEARCH_LIMIT: usize = 100;

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SearchModeArg {
    /// Ranked by BM25 over case-folded words.
    #[default]
    Lexical,
    /// Lines containing the case-folded query.
    Literal,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SearchDetailArg {
    /// `location<TAB>snippet` rows: the cheapest answer.
    #[default]
    Compact,
    /// Rows with a `score` column.
    Score,
    /// Structured hits with concept id, type, body lines and source digest.
    Full,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchArgs {
    path: PathBuf,
    query: String,
    #[serde(default)]
    mode: SearchModeArg,
    /// Answer at most this many passages (1-100).
    #[serde(default = "default_search_limit")]
    limit: NonZeroUsize,
    /// Widen each hit by this many body lines on each side.
    #[serde(default)]
    context: usize,
    /// Only concepts of this type.
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    concept_type: Option<String>,
    /// Only documents matching this gitignore-style pattern.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path_glob: Option<String>,
    #[serde(default)]
    detail: SearchDetailArg,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exclude: Option<Vec<String>>,
}

const fn default_search_limit() -> NonZeroUsize {
    match NonZeroUsize::new(10) {
        Some(value) => value,
        None => unreachable!(),
    }
}

/// At most this many rows answer a `sql` call unless it asks for fewer.
const SQL_ROW_LIMIT: usize = 1_000;

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SqlArgs {
    path: PathBuf,
    /// One read-only query (SELECT, WITH, FROM ..., VALUES) over `concepts`,
    /// `links`, `reserved`, `diagnostics` and, with `spec_template`, one table
    /// per declared type.
    query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exclude: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spec_template: Option<String>,
    /// Return at most this many rows (1-1000).
    #[serde(default = "default_sql_limit")]
    limit: NonZeroUsize,
}

const fn default_sql_limit() -> NonZeroUsize {
    match NonZeroUsize::new(SQL_ROW_LIMIT) {
        Some(value) => value,
        None => unreachable!(),
    }
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InventoryArgs {
    path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exclude: Option<Vec<String>>,
    #[serde(default)]
    digests: bool,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(inline)]
pub enum SchemaFormat {
    #[default]
    Json,
    Zod,
    Pydantic,
    Graphql,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
#[schemars(inline)]
pub enum ZodImport {
    #[default]
    Zod,
    Astro,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SchemaArgs {
    path: PathBuf,
    #[serde(default, rename = "format")]
    schema_format: SchemaFormat,
    #[serde(default)]
    infer_types: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cast: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exclude: Option<Vec<String>>,
    #[serde(default)]
    zod_import: ArgPresence<ZodImport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spec_template: Option<String>,
    /// The bundle's `okf.schema.sql`: declared foreign keys become references.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relational_schema: Option<String>,
    /// A reference's shape: the key's value (`key`) or the embedded schema.
    #[serde(default)]
    refs: ArgPresence<RefsArg>,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
#[schemars(inline)]
pub enum RefsArg {
    #[default]
    Key,
    Embed,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplyArgs {
    path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sql: Option<String>,
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    type_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    field: Option<String>,
    #[serde(default, rename = "from", skip_serializing_if = "Option::is_none")]
    from_value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exclude: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spec_template: Option<String>,
}

impl ApplyArgs {
    fn into_request(
        self,
        mode: commands::WriteMode,
    ) -> Result<commands::TypedApplyRequest, commands::ApplyFailure> {
        let spec = commands::ApplySpec::from_parts(
            self.sql,
            self.type_name,
            self.field,
            self.from_value,
            self.to,
        )?;
        Ok(commands::TypedApplyRequest {
            path: self.path,
            spec,
            exclude: self.exclude.unwrap_or_default(),
            spec_template: self.spec_template,
            mode,
        })
    }
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplyWriteArgs {
    path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sql: Option<String>,
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    type_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    field: Option<String>,
    #[serde(default, rename = "from", skip_serializing_if = "Option::is_none")]
    from_value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exclude: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spec_template: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expected_preview_token: Option<String>,
}

impl ApplyWriteArgs {
    fn into_request(self) -> Result<commands::TypedApplyRequest, commands::ApplyFailure> {
        let apply = ApplyArgs {
            path: self.path,
            sql: self.sql,
            type_name: self.type_name,
            field: self.field,
            from_value: self.from_value,
            to: self.to,
            exclude: self.exclude,
            spec_template: self.spec_template,
        };
        apply.into_request(commands::WriteMode::Commit {
            expected_preview_token: self.expected_preview_token,
        })
    }
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InitArgs {
    path: PathBuf,
    spec_template: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exclude: Option<Vec<String>>,
    #[serde(default)]
    infer_schema: bool,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
#[schemars(inline)]
pub enum ImportConflictPolicy {
    #[default]
    Skip,
    VerifyIdentical,
}

#[derive(Debug)]
enum ImportToolError {
    OverwriteAndConflict,
    Import(ImportError),
}

impl fmt::Display for ImportToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OverwriteAndConflict => {
                f.write_str("overwrite and on_conflict are mutually exclusive")
            }
            Self::Import(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ImportToolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::OverwriteAndConflict => None,
            Self::Import(error) => Some(error),
        }
    }
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportPreviewArgs {
    // Anything DuckDB can scan: a local file, a URL or another source string.
    source: String,
    path: PathBuf,
    #[serde(rename = "type")]
    type_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id_column: Option<String>,
    #[serde(default)]
    overwrite: bool,
    #[serde(default)]
    on_conflict: ArgPresence<ImportConflictPolicy>,
}

impl ImportPreviewArgs {
    fn execute(&self, mode: ImportMode<'_>) -> Result<ImportReport, ImportToolError> {
        let existing = match (self.overwrite, self.on_conflict) {
            (true, ArgPresence::Explicit(ImportConflictPolicy::VerifyIdentical)) => {
                return Err(ImportToolError::Import(ImportError::OverwriteAndVerify));
            }
            (true, ArgPresence::Explicit(ImportConflictPolicy::Skip)) => {
                return Err(ImportToolError::OverwriteAndConflict);
            }
            (true, ArgPresence::Omitted) => ExistingPolicy::Overwrite,
            (false, ArgPresence::Omitted | ArgPresence::Explicit(ImportConflictPolicy::Skip)) => {
                ExistingPolicy::Skip
            }
            (false, ArgPresence::Explicit(ImportConflictPolicy::VerifyIdentical)) => {
                ExistingPolicy::VerifyIdentical
            }
        };
        let request = TypedImportRequest {
            source: &self.source,
            root: &self.path,
            concept_type: &self.type_name,
            id_column: self.id_column.as_deref(),
            existing,
            mode,
        };
        commands::import(&request)
            .map(ImportReport::from)
            .map_err(ImportToolError::Import)
    }
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportWriteArgs {
    // Anything DuckDB can scan: a local file, a URL or another source string.
    source: String,
    path: PathBuf,
    #[serde(rename = "type")]
    type_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id_column: Option<String>,
    #[serde(default)]
    overwrite: bool,
    #[serde(default)]
    on_conflict: ArgPresence<ImportConflictPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    expected_preview_token: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DuckdbExportArgs {
    path: PathBuf,
    // A DuckDB database name: a file, `:memory:` or another DuckDB target.
    #[serde(default = "default_database")]
    database: String,
    #[serde(default = "default_schema")]
    schema: String,
    #[serde(default)]
    overwrite: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    exclude: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spec_template: Option<String>,
}

fn default_database() -> String {
    "knowledge.duckdb".into()
}

fn default_schema() -> String {
    "okf".into()
}

#[derive(Clone)]
pub struct OkfServer {
    profile: ServerProfile,
    tool_router: ToolRouter<Self>,
}

impl OkfServer {
    pub fn new(profile: ServerProfile) -> Self {
        let mut tool_router = Self::read_only_router();
        if profile == ServerProfile::AllowWrite {
            tool_router += Self::write_router();
        }
        Self {
            profile,
            tool_router,
        }
    }

    #[cfg(test)]
    pub const fn profile(&self) -> ServerProfile {
        self.profile
    }
}

/// A tool failure as the client sees it; the only place errors become text.
fn tool_error(error: &dyn std::error::Error) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(error.to_string())])
}

impl OkfServer {
    /// `init_preview`/`init_write`.
    async fn init(&self, args: InitArgs, write: bool) -> CallToolResult {
        native(move || {
            commands::init(
                &args.path,
                exclude(&args.exclude),
                &args.spec_template,
                write,
                args.infer_schema,
            )
        })
        .await
    }
}

/// Run a native command off the async runtime and return its report as
/// structured content, or its error as the tool's error text.
async fn native<T, E>(command: impl FnOnce() -> Result<T, E> + Send + 'static) -> CallToolResult
where
    T: Serialize + Send + 'static,
    E: std::error::Error + Send + 'static,
{
    match tokio::task::spawn_blocking(command).await {
        Ok(Ok(report)) => match serde_json::to_value(report) {
            Ok(value) => CallToolResult::structured(value),
            Err(error) => tool_error(&error),
        },
        Ok(Err(error)) => tool_error(&error),
        Err(error) => tool_error(&error),
    }
}

fn exclude(patterns: &Option<Vec<String>>) -> &[String] {
    patterns.as_deref().unwrap_or_default()
}

#[tool_router(router = read_only_router)]
impl OkfServer {
    #[tool(
        description = "Validate every Markdown file recursively as OKF v0.2.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn check(&self, Parameters(args): Parameters<CheckArgs>) -> CallToolResult {
        native(move || {
            let options = commands::CheckOptions::from_parts(
                args.require_spec.as_deref(),
                args.normative_spec,
                args.classify,
                args.relational_schema.as_deref(),
            )?;
            commands::check(&args.path, exclude(&args.exclude), options)
        })
        .await
    }

    #[tool(
        description = "Count concepts by type and optionally expose deterministic content digests.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn inventory(&self, Parameters(args): Parameters<InventoryArgs>) -> CallToolResult {
        native(move || commands::inventory(&args.path, exclude(&args.exclude), args.digests)).await
    }

    #[tool(
        description = "Run one read-only SQL query over the bundle: tables concepts, links, \
            reserved and diagnostics, plus one table per declared type with spec_template. \
            The query cannot read files or reach the network. `truncated` says whether \
            `limit` cut the rows short.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn sql(&self, Parameters(args): Parameters<SqlArgs>) -> CallToolResult {
        native(move || {
            let options = QueryOptions {
                spec_template: args.spec_template.as_deref(),
                limit: Some(args.limit.get().min(SQL_ROW_LIMIT)),
            };
            commands::sql(&args.path, exclude(&args.exclude), &args.query, options)
        })
        .await
    }

    #[tool(
        description = "Search concept bodies offline. Each non-blank body line is a passage; \
            `lexical` ranks them by BM25, `literal` keeps those containing the query. \
            Compact rows are `location<TAB>snippet` with locations like `path#B12`; \
            `full` adds concept id, type and source digest. Use `context` to read around a hit.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn search(&self, Parameters(args): Parameters<SearchArgs>) -> CallToolResult {
        let answer = tokio::task::spawn_blocking(move || {
            let request = SearchRequest {
                query: &args.query,
                mode: match args.mode {
                    SearchModeArg::Lexical => Mode::Lexical,
                    SearchModeArg::Literal => Mode::Literal,
                },
                limit: args.limit.get().min(SEARCH_LIMIT),
                context: args.context,
                concept_type: args.concept_type.as_deref(),
                path_glob: args.path_glob.as_deref(),
                detail: match args.detail {
                    SearchDetailArg::Compact => Detail::Compact,
                    SearchDetailArg::Score => Detail::Score,
                    SearchDetailArg::Full => Detail::Full,
                },
            };
            commands::search(&args.path, exclude(&args.exclude), &request)
        })
        .await;
        match answer {
            Ok(Ok(SearchOutput::Rows(rows))) => {
                CallToolResult::success(vec![ContentBlock::text(rows)])
            }
            Ok(Ok(full)) => match serde_json::to_value(full) {
                Ok(value) => CallToolResult::structured(value),
                Err(error) => tool_error(&error),
            },
            Ok(Err(error)) => tool_error(&error),
            Err(error) => tool_error(&error),
        }
    }

    #[tool(
        description = "Summarize resolved concept relationships.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn graph(&self, Parameters(args): Parameters<PathArgs>) -> CallToolResult {
        native(move || commands::graph(&args.path, exclude(&args.exclude))).await
    }

    #[tool(
        description = "Export schemas or validation source from one shared contract.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn schema(&self, Parameters(args): Parameters<SchemaArgs>) -> CallToolResult {
        let answer = tokio::task::spawn_blocking(move || {
            let format = match args.schema_format {
                SchemaFormat::Json => commands::SchemaFormat::Json,
                SchemaFormat::Zod => commands::SchemaFormat::Zod,
                SchemaFormat::Pydantic => commands::SchemaFormat::Pydantic,
                SchemaFormat::Graphql => commands::SchemaFormat::Graphql,
            };
            let explicit_zod_import = args.zod_import.into_option().map(|arg| match arg {
                ZodImport::Zod => okf_db::schema::ZodImport::Zod,
                ZodImport::Astro => okf_db::schema::ZodImport::Astro,
            });
            let explicit_refs = args.refs.into_option().map(|arg| match arg {
                RefsArg::Key => RefsMode::Key,
                RefsArg::Embed => RefsMode::Embed,
            });
            let target = commands::RenderTarget::from_parts(
                format,
                explicit_zod_import,
                args.relational_schema,
                explicit_refs,
            )?;
            let plan = commands::RenderSchemaPlan {
                common: commands::SchemaCommonOptions {
                    exclude: args.exclude.unwrap_or_default(),
                    infer_types: args.infer_types,
                    casts: args.cast.unwrap_or_default(),
                    spec_template: args.spec_template,
                },
                target,
            };
            commands::render_schema(&args.path, &plan)
        })
        .await;
        match answer {
            Ok(Ok(commands::RenderedSchema::Json(value))) => CallToolResult::structured(value),
            Ok(Ok(
                commands::RenderedSchema::Zod(text) | commands::RenderedSchema::Pydantic(text),
            )) => CallToolResult::success(vec![ContentBlock::text(text)]),
            Ok(Ok(commands::RenderedSchema::Graphql { sdl, .. })) => {
                CallToolResult::success(vec![ContentBlock::text(sdl.sdl)])
            }
            Ok(Err(error)) => tool_error(&error),
            Err(error) => tool_error(&error),
        }
    }

    #[tool(
        description = "Report which Markdown files are not in canonical form, without \
            changing them. Only syntax is normalized (list markers, emphasis, headings, \
            tables, whitespace); `skipped` names files the rewrite would change the meaning of.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn format_check(&self, Parameters(args): Parameters<PathArgs>) -> CallToolResult {
        native(move || commands::format(&args.path, exclude(&args.exclude), false)).await
    }

    #[tool(
        description = "Preview a frontmatter edit written as SQL: each concept type is a \
            table, each scalar field a VARCHAR column; the final tables say what changes. \
            Returns the changed paths and a preview_token for apply_write.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn apply_preview(&self, Parameters(args): Parameters<ApplyArgs>) -> CallToolResult {
        native(move || {
            let request = args.into_request(commands::WriteMode::Preview)?;
            commands::apply(request)
        })
        .await
    }

    #[tool(
        description = "Plan missing specification files without creating them.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn init_preview(&self, Parameters(args): Parameters<InitArgs>) -> CallToolResult {
        self.init(args, false).await
    }

    #[tool(
        description = "Plan a tabular import without creating or replacing concept files.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn import_preview(
        &self,
        Parameters(args): Parameters<ImportPreviewArgs>,
    ) -> CallToolResult {
        native(move || args.execute(ImportMode::Preview)).await
    }
}

#[tool_router(router = write_router)]
impl OkfServer {
    #[tool(
        description = "Rewrite Markdown files into canonical form: all of them, or on a \
            write error none. Text, code and HTML are kept byte for byte.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn format_write(&self, Parameters(args): Parameters<PathArgs>) -> CallToolResult {
        native(move || commands::format(&args.path, exclude(&args.exclude), true)).await
    }

    #[tool(
        description = "Commit a frontmatter edit written as SQL, as apply_preview describes it. \
            Pass the preview's token as expected_preview_token to refuse a changed candidate.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn apply_write(&self, Parameters(args): Parameters<ApplyWriteArgs>) -> CallToolResult {
        native(move || {
            let request = args.into_request()?;
            commands::apply(request)
        })
        .await
    }

    #[tool(
        description = "Create missing specification files using the existing scaffold service.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn init_write(&self, Parameters(args): Parameters<InitArgs>) -> CallToolResult {
        self.init(args, true).await
    }

    #[tool(
        description = "Commit a tabular import using the existing import service.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn import_write(&self, Parameters(args): Parameters<ImportWriteArgs>) -> CallToolResult {
        native(move || {
            let preview = ImportPreviewArgs {
                source: args.source,
                path: args.path,
                type_name: args.type_name,
                id_column: args.id_column,
                overwrite: args.overwrite,
                on_conflict: args.on_conflict,
            };
            preview.execute(ImportMode::Commit {
                expected_preview_token: args.expected_preview_token.as_deref(),
            })
        })
        .await
    }

    #[tool(
        description = "Materialize the bundle into a persistent DuckDB database.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn duckdb_export(
        &self,
        Parameters(args): Parameters<DuckdbExportArgs>,
    ) -> CallToolResult {
        native(move || {
            let options = ExportOptions {
                database: &args.database,
                schema: &args.schema,
                overwrite: args.overwrite,
                exclude: exclude(&args.exclude),
                spec_template: args.spec_template.as_deref(),
            };
            commands::export(&args.path, &options)
        })
        .await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for OkfServer {
    fn get_info(&self) -> ServerConfig {
        let instructions = match self.profile {
            ServerProfile::ReadOnly => INSTRUCTIONS_READ_ONLY,
            ServerProfile::AllowWrite => INSTRUCTIONS_ALLOW_WRITE,
        };
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("okf-parser", env!("CARGO_PKG_VERSION")))
            .with_instructions(instructions)
    }
}

/// The `Host` header values the HTTP transport accepts.
///
/// `bind` is where the socket listens, not what clients call the server: behind
/// a proxy or on a public hostname the request arrives as `Host:
/// service.example.com`. rmcp's loopback defaults stay, a concrete bind address
/// is added (clients may address it directly), an unspecified one (`0.0.0.0`,
/// `::`) is not, and every `--allowed-host` is added. Validation itself is never
/// disabled: it is the DNS-rebinding protection, so an empty allowlist is an
/// error.
pub fn allowed_hosts(
    defaults: &[String],
    bind: &BindHost,
    extra: &[String],
) -> Result<Vec<String>, &'static str> {
    let mut hosts: Vec<String> = Vec::new();
    for host in defaults.iter().map(String::as_str) {
        let trimmed = host.trim();
        if !trimmed.is_empty() && !hosts.iter().any(|known| known == trimmed) {
            hosts.push(trimmed.to_owned());
        }
    }
    if let Some(bind_header) = bind.concrete_host_header()
        && !hosts.iter().any(|known| known == &bind_header)
    {
        hosts.push(bind_header);
    }
    for host in extra {
        let trimmed = host.trim();
        if trimmed.is_empty() {
            return Err("allowed host must not be empty");
        }
        if !hosts.iter().any(|known| known == trimmed) {
            hosts.push(trimmed.to_owned());
        }
    }
    if hosts.is_empty() {
        return Err("HTTP allowed_hosts must not be empty");
    }
    Ok(hosts)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }
}

pub fn serve(
    transport: TransportConfig,
    profile: ServerProfile,
) -> Result<(), Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async move {
        match transport {
            TransportConfig::Stdio => {
                let service = OkfServer::new(profile)
                    .serve(rmcp::transport::stdio())
                    .await?;
                service.waiting().await?;
            }
            TransportConfig::Http {
                host,
                port,
                allowed_hosts: extra_hosts,
            } => {
                let mut config = StreamableHttpServerConfig::default();
                config.allowed_hosts = allowed_hosts(&config.allowed_hosts, &host, &extra_hosts)?;
                let ct = config.cancellation_token.clone();
                let service = StreamableHttpService::new(
                    move || Ok(OkfServer::new(profile)),
                    Arc::new(LocalSessionManager::default()),
                    config,
                );
                let router = axum::Router::new().nest_service("/mcp", service);
                let listener = match host {
                    BindHost::Ip(ip) => {
                        tokio::net::TcpListener::bind(std::net::SocketAddr::new(ip, port)).await?
                    }
                    BindHost::Hostname(ref hostname) => {
                        tokio::net::TcpListener::bind((hostname.as_str(), port)).await?
                    }
                };
                axum::serve(listener, router)
                    .with_graceful_shutdown(async move {
                        shutdown_signal().await;
                        ct.cancel();
                    })
                    .await?;
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use okf_engine::LoadError;
    use serde_json::json;
    use std::path::Path;

    fn tool_names(server: &OkfServer) -> Vec<String> {
        let mut names: Vec<_> = server
            .tool_router
            .list_all()
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn default_profile_hides_every_commit_tool() {
        let server = OkfServer::new(ServerProfile::ReadOnly);
        assert_eq!(server.profile(), ServerProfile::ReadOnly);
        let names = tool_names(&server);
        assert_eq!(
            names,
            [
                "apply_preview",
                "check",
                "format_check",
                "graph",
                "import_preview",
                "init_preview",
                "inventory",
                "schema",
                "search",
                "sql",
            ]
        );
    }

    #[test]
    fn allow_write_adds_exactly_the_commit_tools() {
        let server = OkfServer::new(ServerProfile::AllowWrite);
        assert_eq!(server.profile(), ServerProfile::AllowWrite);
        let names = tool_names(&server);
        assert_eq!(names.len(), 15);
        for tool in WRITE_TOOLS {
            assert!(names.iter().any(|name| name == tool), "missing {tool}");
        }
    }

    #[test]
    fn arguments_keep_their_wire_names() {
        let args: ApplyArgs =
            serde_json::from_value(json!({"path": "b", "type": "T", "from": "x"})).unwrap();
        assert_eq!(
            serde_json::to_value(args).unwrap(),
            json!({"path": "b", "type": "T", "from": "x"})
        );
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn bind_host_validates_and_normalizes_ipv6_brackets() {
        assert_eq!(
            BindHost::parse("[::]").unwrap(),
            BindHost::Ip(IpAddr::V6(Ipv6Addr::UNSPECIFIED))
        );
        assert_eq!(
            BindHost::parse("::").unwrap(),
            BindHost::Ip(IpAddr::V6(Ipv6Addr::UNSPECIFIED))
        );
        assert_eq!(
            BindHost::parse("[::1]").unwrap().concrete_host_header(),
            Some("[::1]".to_owned())
        );
        assert_eq!(
            BindHost::parse("127.0.0.1").unwrap(),
            BindHost::localhost_ipv4()
        );
        assert_eq!(
            BindHost::parse("localhost").unwrap(),
            BindHost::Hostname("localhost".to_owned())
        );
        for bad in ["", "   ", "[not-ipv6]", "[::1", "host:8000", "a b"] {
            assert!(BindHost::parse(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn allowed_hosts_keep_loopback_and_add_a_concrete_bind_address() {
        let defaults = strings(&["localhost", "127.0.0.1"]);
        assert_eq!(
            allowed_hosts(&defaults, &BindHost::parse("10.0.0.5").unwrap(), &[]).unwrap(),
            strings(&["localhost", "127.0.0.1", "10.0.0.5"])
        );
        assert_eq!(
            allowed_hosts(&defaults, &BindHost::parse("127.0.0.1").unwrap(), &[]).unwrap(),
            strings(&["localhost", "127.0.0.1"])
        );
    }

    #[test]
    fn allowed_hosts_never_treat_an_unspecified_bind_as_a_host() {
        let defaults = strings(&["localhost"]);
        for bind in ["0.0.0.0", "::", "[::]"] {
            let parsed = BindHost::parse(bind).unwrap();
            assert_eq!(
                allowed_hosts(&defaults, &parsed, &strings(&["svc.example.com"])).unwrap(),
                strings(&["localhost", "svc.example.com"]),
                "bind {bind}"
            );
        }
    }

    #[test]
    fn allowed_hosts_reject_empty_result_and_blank_entries() {
        let unspecified = BindHost::parse("0.0.0.0").unwrap();
        assert!(allowed_hosts(&[], &unspecified, &[]).is_err());
        assert!(allowed_hosts(&strings(&["localhost"]), &unspecified, &strings(&["   "])).is_err());
    }

    #[test]
    fn tool_arguments_reject_unknown_keys() {
        let error = serde_json::from_value::<ApplyArgs>(json!({"path": "b", "write": true}))
            .unwrap_err()
            .to_string();
        assert!(error.contains("unknown field `write`"), "{error}");
    }

    #[test]
    fn scalar_defaults_are_concrete_not_nullable() {
        let args: DuckdbExportArgs = serde_json::from_value(json!({"path": "b"})).unwrap();
        assert_eq!(
            serde_json::to_value(args).unwrap(),
            json!({"path": "b", "database": "knowledge.duckdb", "schema": "okf", "overwrite": false})
        );
    }

    #[test]
    fn arg_presence_preserves_enum_schemas_and_distinguishes_omitted_vs_explicit() {
        let import_schema = serde_json::to_value(schemars::schema_for!(ImportPreviewArgs)).unwrap();
        assert_eq!(
            import_schema["properties"]["on_conflict"]["enum"],
            json!(["skip", "verify-identical"])
        );
        let schema_args = serde_json::to_value(schemars::schema_for!(SchemaArgs)).unwrap();
        assert_eq!(
            schema_args["properties"]["zod_import"]["enum"],
            json!(["zod", "astro"])
        );
        assert_eq!(
            schema_args["properties"]["refs"]["enum"],
            json!(["key", "embed"])
        );

        let omitted: SchemaArgs = serde_json::from_value(json!({"path": "."})).unwrap();
        assert_eq!(omitted.zod_import, ArgPresence::Omitted);
        assert_eq!(omitted.refs, ArgPresence::Omitted);

        let explicit: SchemaArgs =
            serde_json::from_value(json!({"path": ".", "zod_import": "zod", "refs": "key"}))
                .unwrap();
        assert_eq!(explicit.zod_import, ArgPresence::Explicit(ZodImport::Zod));
        assert_eq!(explicit.refs, ArgPresence::Explicit(RefsArg::Key));
    }

    #[test]
    fn search_and_sql_reject_zero_limit() {
        assert!(
            serde_json::from_value::<SearchArgs>(json!({"path": ".", "query": "q", "limit": 0}))
                .is_err()
        );
        assert!(
            serde_json::from_value::<SqlArgs>(
                json!({"path": ".", "query": "SELECT 1", "limit": 0})
            )
            .is_err()
        );
    }

    #[test]
    fn path_arguments_keep_a_string_schema() {
        let schema = serde_json::to_value(schemars::schema_for!(DuckdbExportArgs)).unwrap();
        for field in ["path", "database"] {
            assert_eq!(schema["properties"][field]["type"], "string", "{field}");
        }
        let check = serde_json::to_value(schemars::schema_for!(CheckArgs)).unwrap();
        assert_eq!(
            check["properties"]["relational_schema"]["type"],
            json!(["string", "null"])
        );
    }

    #[test]
    fn a_missing_bundle_is_a_typed_graph_error() {
        assert!(matches!(
            commands::graph(Path::new("/definitely/not/a/bundle"), &[]),
            Err(LoadError::Root { .. })
        ));
    }

    #[test]
    fn schema_errors_render_only_at_the_tool_boundary() {
        let error = commands::SchemaFailure::Schema(okf_db::schema::SchemaError::Cast(
            "invalid cast 'x'".into(),
        ));
        let result = tool_error(&error);
        assert_eq!(result.is_error, Some(true));
        assert_eq!(
            serde_json::to_value(&result.content).unwrap()[0]["text"],
            "invalid cast 'x'"
        );
    }

    #[test]
    fn readonly_profile_has_no_write_tools_and_preserves_annotations() {
        let ro = OkfServer::new(ServerProfile::ReadOnly);
        let ro_tools = ro.tool_router.list_all();
        assert_eq!(ro_tools.len(), 10);
        for write_tool in WRITE_TOOLS {
            assert!(!ro_tools.iter().any(|tool| tool.name == write_tool));
        }
        let schema_tool = ro_tools
            .iter()
            .find(|tool| tool.name == "schema")
            .expect("schema tool present in ReadOnly");
        let ann = schema_tool
            .annotations
            .as_ref()
            .expect("schema annotations");
        assert_eq!(
            (
                ann.read_only_hint,
                ann.destructive_hint,
                ann.idempotent_hint,
                ann.open_world_hint
            ),
            (Some(false), Some(true), Some(false), Some(true))
        );
    }

    #[test]
    fn apply_args_reject_simultaneous_sql_and_shorthand() {
        let preview: ApplyArgs = serde_json::from_value(json!({
            "path": ".",
            "sql": "UPDATE Note SET status = 'done'",
            "type": "Note",
            "field": "status",
            "from": "todo",
            "to": "done"
        }))
        .unwrap();
        assert!(matches!(
            preview.into_request(commands::WriteMode::Preview),
            Err(commands::ApplyFailure::Request(_))
        ));

        let write: ApplyWriteArgs = serde_json::from_value(json!({
            "path": ".",
            "sql": "UPDATE Note SET status = 'done'",
            "type": "Note"
        }))
        .unwrap();
        assert!(matches!(
            write.into_request(),
            Err(commands::ApplyFailure::Request(_))
        ));
    }

    #[test]
    fn import_args_reject_overwrite_with_explicit_on_conflict_and_allow_overwrite_alone() {
        let verify: ImportPreviewArgs = serde_json::from_value(json!({
            "source": "a.csv",
            "path": ".",
            "type": "Note",
            "overwrite": true,
            "on_conflict": "verify-identical"
        }))
        .unwrap();
        assert!(matches!(
            verify.execute(ImportMode::Preview),
            Err(ImportToolError::Import(ImportError::OverwriteAndVerify))
        ));

        let skip: ImportPreviewArgs = serde_json::from_value(json!({
            "source": "a.csv",
            "path": ".",
            "type": "Note",
            "overwrite": true,
            "on_conflict": "skip"
        }))
        .unwrap();
        assert!(matches!(
            skip.execute(ImportMode::Preview),
            Err(ImportToolError::OverwriteAndConflict)
        ));

        let overwrite_only: ImportPreviewArgs = serde_json::from_value(json!({
            "source": "a.csv",
            "path": ".",
            "type": "Note",
            "overwrite": true
        }))
        .unwrap();
        assert_eq!(overwrite_only.on_conflict, ArgPresence::Omitted);
        assert!(matches!(
            overwrite_only.execute(ImportMode::Preview),
            Err(ImportToolError::Import(ImportError::Source(_)))
        ));
    }
}
