//! The JSON protocol between the Python shell and this binary (RFC 0024).
//!
//! Every response carries `protocol`, so the shell can refuse a binary it does
//! not understand instead of misreading it. Bump it on any breaking change to a
//! response shape; adding a field is not breaking.

use okf_engine::frontmatter::render_document;
use okf_engine::write::{
    EditOutcome, EditReport, EditRequest, ValidationItem, WriteError, edit_concept,
};
use serde_json::{Map, Value};
use std::path::PathBuf;

use okf_db::declared::{DeclaredSchema, parse_declared_schema};
use okf_db::export::ExportOptions;
use okf_db::import::{ConflictPolicy, ImportReport, TypedImportRequest};
use okf_db::query::{QueryError, QueryOptions, QueryResult, query_bundle};
use okf_db::relational::{RelationalSchema, RelationalSchemaError, parse_relational_schema};
use okf_db::typed::TypedTableError;
use okf_engine::check::{CheckError, CheckReport};
use okf_engine::format::FormatTreeError;
use okf_engine::search::{Detail, Mode, SearchError, SearchOutput, SearchRequest, SearchResults};
use okf_engine::{BundleData, ConceptGraph, GraphSummary, LoadError};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Serialize};

use crate::commands::{
    self, ApplyAnswer, ApplyFailure, ApplyInput, CheckFailure, CheckOptions, ExportAnswer,
    ExportFailure, InitError, InitOutcome, RenderedSchema, SchemaAnswer, SchemaCommonOptions,
    SchemaFailure, SchemaPlan, TypedApplyRequest,
};

pub const PROTOCOL_VERSION: u32 = 1;

/// `__engine-load`: the bundle's records, diagnostics and graph summary.
#[derive(Serialize)]
pub struct LoadResponse<'a> {
    protocol: u32,
    #[serde(flatten)]
    data: &'a BundleData,
    graph: GraphSummary,
}

impl<'a> LoadResponse<'a> {
    pub fn new(data: &'a BundleData) -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            graph: ConceptGraph::from_bundle(data).summary(),
            data,
        }
    }
}

/// Wire error category mapped by the Python shell to an exception type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum ErrorKind {
    Request,
    Io,
    SpecTemplate,
    RelationalSchema,
    DeclaredSchema,
    Query,
    SchemaCast,
    SchemaNameCollision,
    GraphqlNameCollision,
    SchemaReference,
    Projection,
    SchemaExport,
}

/// Why a command could not produce a result; the shell maps `kind` to an exception.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct ProtocolError {
    kind: ErrorKind,
    message: String,
}

impl ProtocolError {
    /// The shell-facing form of an engine error, for a command named `command`.
    /// `kind` says whether the request (`request`) or the environment (`io`)
    /// is at fault; only this layer turns errors into prose.
    fn from_write(error: &WriteError, command: &str) -> Self {
        if let WriteError::Load(load) = error {
            return Self::from_load(load);
        }
        let kind = if error.is_request() {
            ErrorKind::Request
        } else {
            ErrorKind::Io
        };
        let message = match error {
            WriteError::ChangedDuringRead { path } => {
                format!("file changed while {command} was reading it: {path}")
            }
            other => other.to_string(),
        };
        Self { kind, message }
    }

    fn from_query(error: &QueryError) -> Self {
        match error {
            QueryError::SpecTemplate(_) => Self::spec_template(error),
            QueryError::Declared(_) => Self::declared_schema(error),
            QueryError::Query(_) | QueryError::NotAQuery => Self {
                kind: ErrorKind::Query,
                message: error.to_string(),
            },
            QueryError::Typed(TypedTableError::Db(_)) | QueryError::Db(_) => Self::io(error),
            QueryError::Typed(_) => Self::request(error),
        }
    }

    fn from_export(error: &ExportFailure) -> Self {
        match error {
            ExportFailure::SpecTemplate(_) => Self::spec_template(error),
            ExportFailure::Load(load) => Self::from_load(load),
            ExportFailure::Declared(_) => Self::declared_schema(error),
            ExportFailure::InvalidSchema(_) => Self::request(error),
            ExportFailure::Typed(TypedTableError::Db(_)) | ExportFailure::Db(_) => Self::io(error),
            ExportFailure::Typed(_) => Self::request(error),
        }
    }
}

/// A command's answer: `{"protocol", "result"}` or `{"protocol", "error"}`.
#[derive(Debug, Serialize)]
pub struct Response<T> {
    protocol: u32,
    #[serde(flatten)]
    answer: Answer<T>,
}

#[derive(Debug, Serialize)]
enum Answer<T> {
    #[serde(rename = "result")]
    Success(T),
    #[serde(rename = "error")]
    Error(ProtocolError),
}

impl<T> Response<T> {
    fn new(answer: Answer<T>) -> Self {
        Self {
            protocol: PROTOCOL_VERSION,
            answer,
        }
    }
}

/// The JSON shape `preview_concept_edit` / `write_concept_edit` have always
/// returned; serialized directly from the engine's `EditReport`.
#[derive(Debug, PartialEq, Eq)]
pub struct EditWireReport(pub EditReport);

impl From<EditReport> for EditWireReport {
    fn from(report: EditReport) -> Self {
        Self(report)
    }
}

impl Serialize for EditWireReport {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let report = &self.0;
        let empty_paths: &[String] = &[];
        let empty_validation: &[ValidationItem] = &[];
        let single_path = std::slice::from_ref(&report.path);
        let (changed, succeeded, written, validation, conflict_paths, error): (
            bool,
            bool,
            bool,
            &[ValidationItem],
            &[String],
            Option<&str>,
        ) = match &report.outcome {
            EditOutcome::Unchanged => (false, true, false, empty_validation, empty_paths, None),
            EditOutcome::Stale => (
                false,
                false,
                false,
                empty_validation,
                single_path,
                Some("concept source changed since it was read"),
            ),
            EditOutcome::Previewed => (true, true, false, empty_validation, empty_paths, None),
            EditOutcome::Written => (true, true, true, empty_validation, empty_paths, None),
            EditOutcome::Invalid(items) => (
                true,
                false,
                false,
                items.as_slice(),
                empty_paths,
                Some("candidate bundle introduces new normative diagnostics"),
            ),
            EditOutcome::Conflict(paths) => (
                true,
                false,
                false,
                empty_validation,
                paths.as_slice(),
                Some("the bundle changed since edit validated it"),
            ),
        };
        let len = 10 + usize::from(error.is_some());
        let mut state = serializer.serialize_struct("EditWireReport", len)?;
        state.serialize_field("concept_id", &report.concept_id)?;
        state.serialize_field("path", &report.path)?;
        state.serialize_field("source_digest", &report.source_digest)?;
        state.serialize_field("candidate_source_digest", &report.candidate.source)?;
        state.serialize_field("candidate_parsed_digest", &report.candidate.parsed)?;
        state.serialize_field("changed", &changed)?;
        state.serialize_field("succeeded", &succeeded)?;
        state.serialize_field("written", &written)?;
        state.serialize_field("validation", validation)?;
        state.serialize_field("conflict_paths", conflict_paths)?;
        if let Some(error) = error {
            state.serialize_field("error", error)?;
        }
        state.end()
    }
}

impl ProtocolError {
    fn request(error: &dyn std::error::Error) -> Self {
        Self {
            kind: ErrorKind::Request,
            message: error.to_string(),
        }
    }

    fn io(error: &dyn std::error::Error) -> Self {
        Self {
            kind: ErrorKind::Io,
            message: error.to_string(),
        }
    }

    fn spec_template(error: &dyn std::error::Error) -> Self {
        Self {
            kind: ErrorKind::SpecTemplate,
            message: error.to_string(),
        }
    }

    fn from_load(error: &LoadError) -> Self {
        if crate::commands::load_is_request(error) {
            Self::request(error)
        } else {
            Self::io(error)
        }
    }
}

impl<T> From<Result<T, ProtocolError>> for Response<T> {
    fn from(outcome: Result<T, ProtocolError>) -> Self {
        Self::new(match outcome {
            Ok(result) => Answer::Success(result),
            Err(error) => Answer::Error(error),
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckRequest {
    path: PathBuf,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    require_spec: Option<String>,
    #[serde(default)]
    normative_spec: bool,
    #[serde(default)]
    classify: bool,
    #[serde(default)]
    relational_schema: Option<PathBuf>,
}

impl ProtocolError {
    fn from_check(error: &CheckFailure) -> Self {
        match error {
            CheckFailure::NormativeRequiresSpec => Self::request(error),
            CheckFailure::Check(CheckError::SpecTemplate(_)) => Self::spec_template(error),
            CheckFailure::Check(CheckError::Load(load)) => Self::from_load(load),
            CheckFailure::Relational(RelationalSchemaError::Read { .. }) => Self::request(error),
            CheckFailure::Relational(_) => Self::relational_schema(error),
        }
    }

    fn relational_schema(error: &dyn std::error::Error) -> Self {
        Self {
            kind: ErrorKind::RelationalSchema,
            message: error.to_string(),
        }
    }

    fn declared_schema(error: &dyn std::error::Error) -> Self {
        Self {
            kind: ErrorKind::DeclaredSchema,
            message: error.to_string(),
        }
    }
}

/// `__check`: the native check report, for the Python shell's `validate_path`.
pub fn check(request: &str) -> Result<Response<CheckReport>, serde_json::Error> {
    let request: CheckRequest = serde_json::from_str(request)?;
    let outcome = CheckOptions::from_parts(
        request.require_spec.as_deref(),
        request.normative_spec,
        request.classify,
        request.relational_schema.as_deref(),
    )
    .and_then(|options| crate::commands::check(&request.path, &request.exclude, options))
    .map_err(|error| ProtocolError::from_check(&error));
    Ok(outcome.into())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InitRequest {
    path: PathBuf,
    spec_template: String,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    write: bool,
    #[serde(default)]
    infer_schema: bool,
}

/// `__init`: the specification scaffold and, on request, starter schemas.
pub fn init(request: &str) -> Result<Response<InitOutcome>, serde_json::Error> {
    let request: InitRequest = serde_json::from_str(request)?;
    let outcome = crate::commands::init(
        &request.path,
        &request.exclude,
        &request.spec_template,
        request.write,
        request.infer_schema,
    )
    .map_err(|error| match &error {
        InitError::SpecTemplate(_) => ProtocolError::spec_template(&error),
        InitError::Load(load) => ProtocolError::from_load(load),
        InitError::Io(_) | InitError::Infer(_) => ProtocolError::io(&error),
    });
    Ok(outcome.into())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportRequest {
    path: PathBuf,
    database: String,
    schema: String,
    #[serde(default)]
    overwrite: bool,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    spec_template: Option<String>,
}

/// `__export-duckdb`: `Bundle`'s DuckDB export for the Python API.
pub fn export_duckdb(request: &str) -> Result<Response<ExportAnswer>, serde_json::Error> {
    let request: ExportRequest = serde_json::from_str(request)?;
    let options = ExportOptions {
        database: &request.database,
        schema: &request.schema,
        overwrite: request.overwrite,
        exclude: &request.exclude,
        spec_template: request.spec_template.as_deref(),
    };
    let outcome = crate::commands::export(&request.path, &options)
        .map_err(|error| ProtocolError::from_export(&error));
    Ok(outcome.into())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SqlRequest {
    /// The records of the `Bundle` being queried, exactly as `__engine-load`
    /// answered them, so the query sees the caller's snapshot.
    bundle: BundleData,
    query: String,
    #[serde(default)]
    spec_template: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

/// `__sql`: one read-only query over a loaded bundle, for `Bundle.sql()`.
pub fn sql(request: &str) -> Result<Response<QueryResult>, serde_json::Error> {
    let request: SqlRequest = serde_json::from_str(request)?;
    let options = QueryOptions {
        spec_template: request.spec_template.as_deref(),
        limit: request.limit,
    };
    let outcome = query_bundle(&request.bundle, &request.query, options)
        .map_err(|error| ProtocolError::from_query(&error));
    Ok(outcome.into())
}

fn default_mode() -> String {
    "lexical".to_owned()
}

fn default_detail() -> String {
    "compact".to_owned()
}

const fn default_search_limit() -> i64 {
    10
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchRequestJson {
    /// The records of the `Bundle` being searched, as `__engine-load` answered them.
    bundle: BundleData,
    query: String,
    #[serde(default = "default_mode")]
    mode: String,
    #[serde(default = "default_search_limit")]
    limit: i64,
    #[serde(default)]
    context: i64,
    #[serde(default)]
    concept_type: Option<String>,
    #[serde(default)]
    path_glob: Option<String>,
    #[serde(default = "default_detail")]
    detail: String,
    #[serde(default)]
    profile: Option<String>,
}

fn run_search(request: &SearchRequestJson) -> Result<SearchOutput, ProtocolError> {
    let invalid = |error: SearchError| ProtocolError::request(&error);
    let context =
        usize::try_from(request.context).map_err(|_| invalid(SearchError::NegativeContext))?;
    let mode: Mode = request.mode.parse().map_err(invalid)?;
    let detail: Detail = request.detail.parse().map_err(invalid)?;
    if let Some(profile) = &request.profile {
        return Err(invalid(SearchError::Profile(profile.clone())));
    }
    let search = SearchRequest {
        query: &request.query,
        mode,
        // A negative limit is as unanswerable as zero.
        limit: usize::try_from(request.limit).unwrap_or(0),
        context,
        concept_type: request.concept_type.as_deref(),
        path_glob: request.path_glob.as_deref(),
        detail,
    };
    okf_engine::search::search(&request.bundle.concepts, &search).map_err(invalid)
}

/// A search answer as an object, which every protocol result is.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum SearchAnswer {
    Rows { rows: String },
    Full(SearchResults),
}

impl From<SearchOutput> for SearchAnswer {
    fn from(output: SearchOutput) -> Self {
        match output {
            SearchOutput::Rows(rows) => Self::Rows { rows },
            SearchOutput::Full(results) => Self::Full(results),
        }
    }
}

/// `__search`: RFC 0016 search over the `Bundle` the caller holds.
pub fn search(request: &str) -> Result<Response<SearchAnswer>, serde_json::Error> {
    let request: SearchRequestJson = serde_json::from_str(request)?;
    Ok(run_search(&request).map(SearchAnswer::from).into())
}

/// What `__schema` answers: the contracts themselves, or one rendering.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum SchemaTarget {
    Contracts,
    Json,
    Zod,
    Pydantic,
    Graphql,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SchemaRequestJson {
    path: PathBuf,
    target: SchemaTarget,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    infer_types: bool,
    #[serde(default)]
    casts: Vec<String>,
    #[serde(default)]
    zod_import: okf_db::schema::ZodImport,
    #[serde(default)]
    spec_template: Option<String>,
    #[serde(default)]
    relational_schema: Option<String>,
    #[serde(default)]
    refs: okf_db::schema::RefsMode,
}

/// Typed wire response for `__schema`.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum SchemaProtocolAnswer {
    Contracts {
        contracts: Vec<okf_db::schema::Contract>,
    },
    Json(Value),
    Text {
        text: String,
    },
    Graphql {
        #[serde(flatten)]
        sdl: okf_db::schema::GraphqlSdl,
        contracts: Vec<okf_db::schema::Contract>,
    },
}

fn schema_error(error: &okf_db::schema::SchemaError) -> ProtocolError {
    use okf_db::schema::SchemaError;
    match error {
        SchemaError::Load(load) => ProtocolError::from_load(load),
        other => {
            let kind = match other {
                SchemaError::Load(_) => unreachable!(),
                SchemaError::Cast(_) => ErrorKind::SchemaCast,
                SchemaError::NameCollision(_) => ErrorKind::SchemaNameCollision,
                SchemaError::GraphqlNameCollision(_) => ErrorKind::GraphqlNameCollision,
                SchemaError::Reference(_) => ErrorKind::SchemaReference,
                SchemaError::Projection(_) => ErrorKind::Projection,
                SchemaError::Export(_) => ErrorKind::SchemaExport,
                SchemaError::SpecTemplate(_) => ErrorKind::SpecTemplate,
                SchemaError::Relational(_) => ErrorKind::RelationalSchema,
            };
            ProtocolError {
                kind,
                message: other.to_string(),
            }
        }
    }
}

fn run_schema(request: SchemaRequestJson) -> Result<SchemaProtocolAnswer, ProtocolError> {
    use okf_db::schema::{RefsMode, ZodImport};
    let explicit_zod_import = (request.zod_import != ZodImport::Zod).then_some(request.zod_import);
    let explicit_refs = (request.refs != RefsMode::Key).then_some(request.refs);
    let target = match request.target {
        SchemaTarget::Contracts => commands::SchemaTarget::from_contracts_parts(
            explicit_zod_import,
            request.relational_schema,
            explicit_refs,
        ),
        SchemaTarget::Json => commands::RenderTarget::from_parts(
            commands::SchemaFormat::Json,
            explicit_zod_import,
            request.relational_schema,
            explicit_refs,
        )
        .map(commands::SchemaTarget::Render),
        SchemaTarget::Zod => commands::RenderTarget::from_parts(
            commands::SchemaFormat::Zod,
            explicit_zod_import,
            request.relational_schema,
            explicit_refs,
        )
        .map(commands::SchemaTarget::Render),
        SchemaTarget::Pydantic => commands::RenderTarget::from_parts(
            commands::SchemaFormat::Pydantic,
            explicit_zod_import,
            request.relational_schema,
            explicit_refs,
        )
        .map(commands::SchemaTarget::Render),
        SchemaTarget::Graphql => commands::RenderTarget::from_parts(
            commands::SchemaFormat::Graphql,
            explicit_zod_import,
            request.relational_schema,
            explicit_refs,
        )
        .map(commands::SchemaTarget::Render),
    }
    .map_err(|failure| match failure {
        SchemaFailure::Schema(error) => schema_error(&error),
        SchemaFailure::Python(error) => ProtocolError::io(&error),
    })?;
    let plan = SchemaPlan {
        common: SchemaCommonOptions {
            exclude: request.exclude,
            infer_types: request.infer_types,
            casts: request.casts,
            spec_template: request.spec_template,
        },
        target,
    };
    let answer = commands::schema_plan(&request.path, &plan).map_err(|failure| match failure {
        SchemaFailure::Schema(error) => schema_error(&error),
        SchemaFailure::Python(error) => ProtocolError::io(&error),
    })?;
    Ok(match answer {
        SchemaAnswer::Contracts(contracts) => SchemaProtocolAnswer::Contracts { contracts },
        SchemaAnswer::Rendered(RenderedSchema::Json(value)) => SchemaProtocolAnswer::Json(value),
        SchemaAnswer::Rendered(RenderedSchema::Zod(text) | RenderedSchema::Pydantic(text)) => {
            SchemaProtocolAnswer::Text { text }
        }
        SchemaAnswer::Rendered(RenderedSchema::Graphql { sdl, contracts }) => {
            SchemaProtocolAnswer::Graphql { sdl, contracts }
        }
    })
}

/// `__schema`: a bundle's schema contracts, or one rendering of them.
pub fn schema(request: &str) -> Result<Response<SchemaProtocolAnswer>, serde_json::Error> {
    let request: SchemaRequestJson = serde_json::from_str(request)?;
    Ok(run_schema(request).into())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImportRequestJson {
    source: String,
    path: PathBuf,
    concept_type: String,
    #[serde(default)]
    id_column: Option<String>,
    #[serde(default)]
    write: bool,
    #[serde(default)]
    overwrite: bool,
    #[serde(default)]
    on_conflict: ConflictPolicy,
    #[serde(default)]
    expected_preview_token: Option<String>,
}

/// `__import`: plan, and with `write` perform, one tabular import.
pub fn import(request: &str) -> Result<Response<ImportReport>, serde_json::Error> {
    let request: ImportRequestJson = serde_json::from_str(request)?;
    let legacy = okf_db::import::ImportRequest {
        source: &request.source,
        root: &request.path,
        concept_type: &request.concept_type,
        id_column: request.id_column.as_deref(),
        write: request.write,
        overwrite: request.overwrite,
        on_conflict: request.on_conflict,
        expected_preview_token: request.expected_preview_token.as_deref(),
    };
    let outcome = TypedImportRequest::try_from(&legacy)
        .and_then(|typed| crate::commands::import(&typed))
        .map(ImportReport::from)
        .map_err(|error| {
            if error.is_request() {
                ProtocolError::request(&error)
            } else {
                ProtocolError::io(&error)
            }
        });
    Ok(outcome.into())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FormatRequest {
    path: PathBuf,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    write: bool,
}

/// `__format`: check or rewrite the canonical Markdown form of a tree.
pub fn format(request: &str) -> Result<Response<crate::commands::FormatAnswer>, serde_json::Error> {
    let request: FormatRequest = serde_json::from_str(request)?;
    Ok(
        crate::commands::format(&request.path, &request.exclude, request.write)
            .map_err(|error| match &error {
                FormatTreeError::Load(load) if crate::commands::load_is_request(load) => {
                    ProtocolError::request(&error)
                }
                FormatTreeError::Load(_) | FormatTreeError::Write(_) => ProtocolError::io(&error),
            })
            .into(),
    )
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeclaredSchemaRequest {
    sql: String,
    concept_type: String,
}

/// `__declared-schema`: run one `.schema.sql` and read its table back.
pub fn declared_schema(request: &str) -> Result<Response<DeclaredSchema>, serde_json::Error> {
    let request: DeclaredSchemaRequest = serde_json::from_str(request)?;
    let outcome = parse_declared_schema(&request.sql, &request.concept_type)
        .map_err(|error| ProtocolError::declared_schema(&error));
    Ok(outcome.into())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RelationalSchemaRequest {
    sql: String,
}

/// `__relational-schema`: run one relational schema and read its keys back.
pub fn relational_schema(request: &str) -> Result<Response<RelationalSchema>, serde_json::Error> {
    let request: RelationalSchemaRequest = serde_json::from_str(request)?;
    let outcome = parse_relational_schema(&request.sql)
        .map_err(|error| ProtocolError::relational_schema(&error));
    Ok(outcome.into())
}

/// `__edit`: preview or commit one concept's body replacement.
pub fn edit(request: &str) -> Result<Response<EditWireReport>, serde_json::Error> {
    let request: EditRequest = serde_json::from_str(request)?;
    Ok(Response::new(match edit_concept(&request) {
        Ok(report) => Answer::Success(report.into()),
        Err(error) => Answer::Error(ProtocolError::from_write(&error, "edit")),
    }))
}

/// `__apply`: plan an apply in DuckDB and commit it on the write engine.
pub fn apply(request: &str) -> Result<Response<ApplyAnswer>, serde_json::Error> {
    let request: ApplyInput = serde_json::from_str(request)?;
    let outcome = TypedApplyRequest::try_from(request)
        .and_then(crate::commands::apply)
        .map_err(|error| match &error {
            ApplyFailure::Request(_) => ProtocolError::request(&error),
            ApplyFailure::Write(write) => ProtocolError::from_write(write, "apply"),
        });
    Ok(outcome.into())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InventoryRequest {
    path: PathBuf,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    digests: bool,
}

/// `__inventory`: concepts counted by type and optionally per-concept digests.
pub fn inventory(
    request: &str,
) -> Result<Response<okf_engine::check::Inventory>, serde_json::Error> {
    let request: InventoryRequest = serde_json::from_str(request)?;
    Ok(
        crate::commands::inventory(&request.path, &request.exclude, request.digests)
            .map_err(|error| ProtocolError::from_load(&error))
            .into(),
    )
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphRequest {
    path: PathBuf,
    #[serde(default)]
    exclude: Vec<String>,
}

/// `__graph`: the resolved concept graph summary for a bundle.
pub fn graph(request: &str) -> Result<Response<crate::commands::GraphReport>, serde_json::Error> {
    let request: GraphRequest = serde_json::from_str(request)?;
    Ok(crate::commands::graph(&request.path, &request.exclude)
        .map_err(|error| ProtocolError::from_load(&error))
        .into())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FormatTextRequest {
    documents: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum FormatTextOutcome {
    Formatted { text: String },
    Skipped { error: String },
}

#[derive(Debug, Serialize)]
pub struct FormatTextAnswer {
    documents: Vec<FormatTextOutcome>,
}

/// `__format-text`: format Markdown strings without touching the filesystem.
pub fn format_text(request: &str) -> Result<Response<FormatTextAnswer>, serde_json::Error> {
    let request: FormatTextRequest = serde_json::from_str(request)?;
    let documents = request
        .documents
        .iter()
        .map(|text| match okf_engine::format::format_markdown(text) {
            Ok(formatted) => FormatTextOutcome::Formatted { text: formatted },
            Err(error) => FormatTextOutcome::Skipped {
                error: error.to_string(),
            },
        })
        .collect();
    Ok(Ok(FormatTextAnswer { documents }).into())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewDocument {
    frontmatter: Map<String, Value>,
    #[serde(default)]
    body: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RenderRequest {
    documents: Vec<NewDocument>,
}

/// The rendered documents, in request order.
#[derive(Debug, Serialize)]
pub struct Rendered {
    documents: Vec<String>,
}

/// `__render`: the canonical text of new OKF documents, in one batch.
pub fn render(request: &str) -> Result<Response<Rendered>, serde_json::Error> {
    let request: RenderRequest = serde_json::from_str(request)?;
    let rendered = request
        .documents
        .iter()
        .map(|document| render_document(&document.frontmatter, &document.body))
        .collect::<Result<Vec<_>, _>>()
        .map(|documents| Rendered { documents })
        .map_err(|error| ProtocolError::request(&error));
    Ok(rendered.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_response_is_versioned_and_carries_the_graph() {
        let data = BundleData {
            root: "/b".into(),
            concepts: Vec::new(),
            reserved: Vec::new(),
            links: Vec::new(),
            diagnostics: Vec::new(),
            markdown_count: 0,
        };
        let value = serde_json::to_value(LoadResponse::new(&data)).unwrap();
        assert_eq!(value["protocol"], PROTOCOL_VERSION);
        assert_eq!(value["root"], "/b");
        assert_eq!(value["graph"]["nodes"], 0);
        assert_eq!(value["graph"]["directed_acyclic"], true);
    }

    #[test]
    fn request_errors_are_reported_not_raised() {
        let request = r#"{"path": "/definitely/not/a/bundle", "concept_id": "a",
            "body": "", "expected_source_digest": "d"}"#;
        let value = serde_json::to_value(edit(request).unwrap()).unwrap();
        assert_eq!(value["protocol"], PROTOCOL_VERSION);
        assert_eq!(value["error"]["kind"], "request");
        assert!(value.get("result").is_none());
    }

    #[test]
    fn a_result_carries_no_error_key() {
        let value = serde_json::to_value(Response::new(Answer::<u8>::Success(7))).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"protocol": PROTOCOL_VERSION, "result": 7})
        );
    }

    #[test]
    fn a_file_changing_during_the_read_is_worded_for_the_command() {
        let error = WriteError::ChangedDuringRead {
            path: "a.md".into(),
        };
        assert_eq!(
            ProtocolError::from_write(&error, "edit"),
            ProtocolError {
                kind: ErrorKind::Request,
                message: "file changed while edit was reading it: a.md".into(),
            }
        );
    }

    #[test]
    fn stale_and_refused_edits_keep_the_legacy_shape() {
        let report = |outcome| EditReport {
            concept_id: "a".into(),
            path: "a.md".into(),
            source_digest: "s".into(),
            candidate: okf_engine::write::Digests {
                source: "cs".into(),
                parsed: "cp".into(),
            },
            outcome,
        };
        let stale = serde_json::to_value(EditWireReport::from(report(EditOutcome::Stale))).unwrap();
        assert_eq!(stale["succeeded"], false);
        assert_eq!(stale["changed"], false);
        assert_eq!(stale["conflict_paths"], serde_json::json!(["a.md"]));
        let written =
            serde_json::to_value(EditWireReport::from(report(EditOutcome::Written))).unwrap();
        assert_eq!(written["written"], true);
        assert!(written.get("error").is_none());
        let conflict =
            serde_json::to_value(EditWireReport::from(report(EditOutcome::Conflict(vec![
                "b.md".into(),
            ]))))
            .unwrap();
        assert_eq!(conflict["succeeded"], false);
        assert_eq!(conflict["changed"], true);
        assert_eq!(conflict["written"], false);
        assert_eq!(conflict["conflict_paths"], serde_json::json!(["b.md"]));
    }

    #[test]
    fn engine_errors_map_to_request_or_io() {
        let unknown = ProtocolError::from_write(&WriteError::UnknownConcept("x".into()), "edit");
        assert_eq!(unknown.kind, ErrorKind::Request);
        assert_eq!(unknown.message, "concept does not exist exactly once: x");
        let io =
            ProtocolError::from_write(&WriteError::Io(std::io::Error::other("disk full")), "edit");
        assert_eq!(
            io,
            ProtocolError {
                kind: ErrorKind::Io,
                message: "disk full".into(),
            }
        );
    }

    #[test]
    fn check_requests_report_a_bad_template_as_its_own_kind() {
        let dir = std::env::temp_dir();
        let request = serde_json::json!({
            "path": dir, "require_spec": "docs/types.md"
        })
        .to_string();
        let value = serde_json::to_value(check(&request).unwrap()).unwrap();
        assert_eq!(value["error"]["kind"], "spec_template");
        assert_eq!(
            value["error"]["message"],
            r#"specification template must contain {slug}: "docs/types.md""#
        );
    }

    #[test]
    fn a_missing_root_is_a_request_error_for_every_command() {
        let check_request = r#"{"path": "/definitely/not/a/bundle"}"#;
        let value = serde_json::to_value(check(check_request).unwrap()).unwrap();
        assert_eq!(value["error"]["kind"], "request");
        let init_request = r#"{"path": "/definitely/not/a/bundle", "spec_template": "{slug}.md"}"#;
        let value = serde_json::to_value(init(init_request).unwrap()).unwrap();
        assert_eq!(value["error"]["kind"], "request");
    }

    fn bundle(name: &str, files: &[(&str, &str)]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("okf-protocol-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        for (path, text) in files {
            std::fs::write(root.join(path), text).unwrap();
        }
        root
    }

    #[test]
    fn a_check_runs_the_relational_schema_natively() {
        let root = bundle(
            "relational",
            &[
                ("a.md", "---\ntype: Book\nisbn: '1'\n---\n"),
                ("b.md", "---\ntype: Book\nisbn: '1'\n---\n"),
                ("okf.schema.sql", "CREATE TABLE Book (isbn VARCHAR UNIQUE);"),
            ],
        );
        let request =
            serde_json::json!({"path": root, "relational_schema": "okf.schema.sql"}).to_string();
        let value = serde_json::to_value(check(&request).unwrap()).unwrap();
        let broken = serde_json::json!({"path": root, "relational_schema": "missing.sql"});
        let missing = serde_json::to_value(check(&broken.to_string()).unwrap()).unwrap();
        std::fs::write(root.join("bad.sql"), "CREATE TABLE (").unwrap();
        let script = serde_json::json!({"path": root, "relational_schema": "bad.sql"});
        let failed = serde_json::to_value(check(&script.to_string()).unwrap()).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        let result = &value["result"];
        assert_eq!(result["conformant"], false);
        assert_eq!(result["diagnostics"][0]["code"], "OKF021");
        assert_eq!(result["diagnostics"][0]["path"], "b.md");
        assert_eq!(missing["error"]["kind"], "request");
        assert_eq!(failed["error"]["kind"], "relational_schema");
    }

    #[test]
    fn sql_runs_over_the_snapshot_it_is_given() {
        let request = serde_json::json!({
            "bundle": {
                "root": "/nowhere", "concepts": [], "reserved": [], "links": [],
                "diagnostics": [], "markdown_count": 0, "graph": {"nodes": 0}
            },
            "query": "SELECT count(*) AS n FROM concepts"
        });
        let value = serde_json::to_value(sql(&request.to_string()).unwrap()).unwrap();
        assert_eq!(value["result"]["rows"], serde_json::json!([[0]]));
        assert_eq!(value["result"]["columns"][0]["type"], "BIGINT");
        let broken = serde_json::json!({"bundle": request["bundle"], "query": "SELEC 1"});
        let value = serde_json::to_value(sql(&broken.to_string()).unwrap()).unwrap();
        assert_eq!(value["error"]["kind"], "query");
    }

    #[test]
    fn schemas_are_read_back_from_the_catalog() {
        let declared = serde_json::json!({
            "sql": "CREATE TABLE note (due DATE, n DECIMAL(9,2));", "concept_type": "Note"
        });
        let value = serde_json::to_value(declared_schema(&declared.to_string()).unwrap()).unwrap();
        assert_eq!(value["result"]["table_name"], "note");
        assert_eq!(
            value["result"]["columns"][1]["logical_type"]["precision"],
            9
        );
        let missing = serde_json::json!({"sql": "SELECT 1;", "concept_type": "Note"});
        let value = serde_json::to_value(declared_schema(&missing.to_string()).unwrap()).unwrap();
        assert_eq!(value["error"]["kind"], "declared_schema");
        let relational = serde_json::json!({
            "sql": "CREATE TABLE a (k VARCHAR PRIMARY KEY); \
                    CREATE TABLE b (r VARCHAR REFERENCES a(k));"
        });
        let value =
            serde_json::to_value(relational_schema(&relational.to_string()).unwrap()).unwrap();
        assert_eq!(value["result"]["keys"][0]["primary"], true);
        assert_eq!(value["result"]["foreign_keys"][0]["referenced_table"], "a");
    }

    #[test]
    fn an_export_refusal_is_a_result_with_the_existing_tables() {
        let root = bundle("export", &[("a.md", "---\ntype: Note\n---\n")]);
        let database = root.join("out.duckdb");
        let request = serde_json::json!({
            "path": root, "database": database, "schema": "okf"
        })
        .to_string();
        let first = serde_json::to_value(export_duckdb(&request).unwrap()).unwrap();
        let second = serde_json::to_value(export_duckdb(&request).unwrap()).unwrap();
        let bad = serde_json::json!({"path": root, "database": database, "schema": "1x"});
        let invalid = serde_json::to_value(export_duckdb(&bad.to_string()).unwrap()).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(first["result"]["concept_count"], 1);
        assert_eq!(
            second["result"]["existing_tables"],
            serde_json::json!(["concepts", "links", "reserved", "diagnostics"])
        );
        assert_eq!(invalid["error"]["kind"], "request");
    }

    #[test]
    fn apply_outcomes_keep_the_legacy_shape() {
        use okf_engine::write::{ApplyOutcome, ApplyReport};
        let result = |outcome| {
            serde_json::to_value(ApplyAnswer::from(ApplyReport {
                outcome,
                preview_token: Some("t".into()),
            }))
            .unwrap()
        };
        let written = result(ApplyOutcome::Written(vec!["a.md".into()]));
        assert_eq!(
            written,
            serde_json::json!({
                "changed_paths": ["a.md"], "skipped_paths": [], "succeeded": true,
                "written": true, "validation": [], "conflict_paths": [], "preview_token": "t"
            })
        );
        let mismatch = result(ApplyOutcome::TokenMismatch(vec!["a.md".into()]));
        assert_eq!(mismatch["succeeded"], false);
        assert_eq!(mismatch["conflict_paths"], serde_json::json!(["a.md"]));
        assert_eq!(
            mismatch["error"],
            "apply candidate no longer matches the reviewed preview"
        );
        let lossy = serde_json::to_value(ApplyAnswer::from(ApplyReport {
            outcome: ApplyOutcome::Lossy(vec!["b.md".into()]),
            preview_token: None,
        }))
        .unwrap();
        assert!(lossy.get("preview_token").is_none());
        assert_eq!(lossy["skipped_paths"], serde_json::json!(["b.md"]));
    }

    #[test]
    fn apply_plans_and_previews_in_one_request() {
        let root = bundle(
            "apply",
            &[
                ("a.md", "---\ntype: Note\nstatus: draft # keep\n---\n"),
                ("b.md", "---\ntype: Note\nstatus: final\n---\n"),
            ],
        );
        let sugar = serde_json::json!({
            "path": root, "type": "Note", "field": "status", "from": "draft", "to": "final"
        });
        let preview = serde_json::to_value(apply(&sugar.to_string()).unwrap()).unwrap();
        let broken = serde_json::json!({"path": root, "sql": "UPDATE Nope SET x = 1"});
        let failed = serde_json::to_value(apply(&broken.to_string()).unwrap()).unwrap();
        let incomplete = serde_json::json!({"path": root, "type": "Note"});
        let refused = serde_json::to_value(apply(&incomplete.to_string()).unwrap()).unwrap();
        let untouched = std::fs::read_to_string(root.join("a.md")).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            preview["result"]["changed_paths"],
            serde_json::json!(["a.md"])
        );
        assert_eq!(preview["result"]["written"], false);
        assert!(untouched.contains("draft"));
        assert_eq!(failed["result"]["succeeded"], false);
        assert!(
            failed["result"]["error"]
                .as_str()
                .unwrap()
                .starts_with("script failed")
        );
        assert_eq!(refused["error"]["kind"], "request");
    }

    #[test]
    fn render_batches_documents_and_refuses_non_string_scalars() {
        let ok = serde_json::to_value(
            render(r##"{"documents": [{"frontmatter": {"type": "Note"}, "body": "# A\n"}]}"##)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            ok["result"]["documents"],
            serde_json::json!(["---\ntype: Note\n---\n# A\n"])
        );
        let refused = serde_json::to_value(
            render(r#"{"documents": [{"frontmatter": {"type": "Note", "n": 1}}]}"#).unwrap(),
        )
        .unwrap();
        assert_eq!(refused["error"]["kind"], "request");
    }

    #[test]
    fn malformed_requests_are_rejected() {
        assert!(edit(r#"{"path": "/b", "unknown": 1}"#).is_err());
    }

    #[test]
    fn apply_rejects_simultaneous_sql_and_shorthand_as_request_error() {
        let req = serde_json::json!({
            "path": ".",
            "sql": "UPDATE Note SET status = 'final'",
            "type": "Note",
            "field": "status",
            "from": "draft",
            "to": "final"
        });
        let value = serde_json::to_value(apply(&req.to_string()).unwrap()).unwrap();
        assert_eq!(value["error"]["kind"], "request");

        let empty = serde_json::json!({"path": "."});
        let value = serde_json::to_value(apply(&empty.to_string()).unwrap()).unwrap();
        assert_eq!(value["error"]["kind"], "request");
    }

    #[test]
    fn check_rejects_normative_spec_without_require_spec_as_request_error() {
        let req = serde_json::json!({"path": ".", "normative_spec": true});
        let value = serde_json::to_value(check(&req.to_string()).unwrap()).unwrap();
        assert_eq!(value["error"]["kind"], "request");
    }

    #[test]
    fn schema_rejects_invalid_target_combinations() {
        for req in [
            serde_json::json!({"path": ".", "target": "graphql", "relational_schema": "okf.schema.sql"}),
            serde_json::json!({"path": ".", "target": "graphql", "refs": "embed"}),
            serde_json::json!({"path": ".", "target": "json", "zod_import": "astro"}),
            serde_json::json!({"path": ".", "target": "json", "refs": "embed"}),
        ] {
            let value = serde_json::to_value(schema(&req.to_string()).unwrap()).unwrap();
            assert_eq!(value["error"]["kind"], "schema_export", "{req}");
        }
    }

    #[test]
    fn import_rejects_overwrite_with_verify_identical_and_token_without_write() {
        let conflict = serde_json::json!({
            "source": "a.csv",
            "path": ".",
            "concept_type": "Note",
            "overwrite": true,
            "on_conflict": "verify-identical"
        });
        let value = serde_json::to_value(import(&conflict.to_string()).unwrap()).unwrap();
        assert_eq!(value["error"]["kind"], "request");

        let token = serde_json::json!({
            "source": "a.csv",
            "path": ".",
            "concept_type": "Note",
            "write": false,
            "expected_preview_token": "tok"
        });
        let value = serde_json::to_value(import(&token.to_string()).unwrap()).unwrap();
        assert_eq!(value["error"]["kind"], "request");
    }

    #[test]
    fn write_load_error_preserves_request_and_io_classification() {
        let request_load =
            WriteError::Load(LoadError::NotADirectory(PathBuf::from("/tmp/not-a-dir")));
        assert_eq!(
            ProtocolError::from_write(&request_load, "edit").kind,
            ErrorKind::Request
        );
        let io_err = WriteError::Io(std::io::Error::other("disk down"));
        assert_eq!(
            ProtocolError::from_write(&io_err, "edit").kind,
            ErrorKind::Io
        );
    }

    #[test]
    fn query_typed_schema_error_maps_to_request_and_export_db_error_to_io() {
        let alias_err = QueryError::Typed(TypedTableError::TypeAlias {
            types: ["Note".into(), "note".into()],
        });
        assert_eq!(
            ProtocolError::from_query(&alias_err).kind,
            ErrorKind::Request
        );
        let export_db = ExportFailure::Db(Box::new(std::io::Error::other("db unavailable")));
        assert_eq!(ProtocolError::from_export(&export_db).kind, ErrorKind::Io);
        let export_invalid = ExportFailure::InvalidSchema("1x".into());
        assert_eq!(
            ProtocolError::from_export(&export_invalid).kind,
            ErrorKind::Request
        );
    }

    #[test]
    fn schema_graphql_refs_embed_reports_graphql_specific_error() {
        let req = serde_json::json!({"path": ".", "target": "graphql", "refs": "embed"});
        let value = serde_json::to_value(schema(&req.to_string()).unwrap()).unwrap();
        assert_eq!(value["error"]["kind"], "schema_export");
        assert_eq!(
            value["error"]["message"],
            "GraphQL schema export does not accept --refs=embed"
        );
    }

    #[cfg(unix)]
    #[test]
    fn discover_rejects_non_utf8_markdown_path() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let root = bundle("non-utf8", &[]);
        let bad_dir = root.join(OsStr::from_bytes(b"bad-\xff"));
        std::fs::create_dir_all(&bad_dir).unwrap();
        std::fs::write(bad_dir.join("note.md"), "---\ntype: Note\n---\n").unwrap();
        let request = serde_json::json!({"path": root}).to_string();
        let value = serde_json::to_value(discover(&request).unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(value["error"]["kind"], "request");
    }

    #[test]
    fn inventory_and_graph_protocol_commands_return_reports() {
        let root = bundle(
            "inv-graph",
            &[
                ("a.md", "---\ntype: Note\ntitle: A\n---\nSee [B](b.md).\n"),
                ("b.md", "---\ntype: Note\ntitle: B\n---\nBody.\n"),
            ],
        );
        let inv_req = serde_json::json!({"path": root, "digests": true}).to_string();
        let inv = serde_json::to_value(inventory(&inv_req).unwrap()).unwrap();
        assert_eq!(inv["protocol"], PROTOCOL_VERSION);
        assert_eq!(inv["result"]["types"][0]["concept_type"], "Note");
        assert_eq!(inv["result"]["types"][0]["concept_count"], 2);
        assert_eq!(inv["result"]["digests"].as_array().unwrap().len(), 2);

        let graph_req = serde_json::json!({"path": root}).to_string();
        let gr = serde_json::to_value(graph(&graph_req).unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(gr["protocol"], PROTOCOL_VERSION);
        assert_eq!(gr["result"]["nodes"], 2);
        assert_eq!(gr["result"]["edges"], 1);
    }

    #[test]
    fn format_text_and_parse_emit_expected_shapes() {
        let fmt_req =
            serde_json::json!({"documents": ["---\nb: 2\na: 1\n---\n*hi*\n"]}).to_string();
        let fmt = serde_json::to_value(format_text(&fmt_req).unwrap()).unwrap();
        assert_eq!(fmt["protocol"], PROTOCOL_VERSION);
        assert_eq!(
            fmt["result"]["documents"][0]["text"],
            "---\na: 1\nb: 2\n---\n\n*hi*\n"
        );

        let parse_req = serde_json::json!({
            "documents": [
                {"text": "---\nb: 2\na: 1\n---\nBody\n"},
                {"text": "Plain\n", "optional": true}
            ]
        })
        .to_string();
        let parsed = serde_json::to_value(parse(&parse_req).unwrap()).unwrap();
        assert_eq!(
            parsed["result"]["documents"][0]["frontmatter_json"],
            r#"{"a":"1","b":"2"}"#
        );
        assert!(parsed["result"]["documents"][1]["frontmatter_json"].is_null());
    }

    #[test]
    fn git_commit_format_returns_invalid_for_bad_authored_message() {
        let req = serde_json::json!({
            "format": {
                "subject": "Line 1\nLine 2",
                "authored_metadata": {},
                "body": "",
                "has_envelope": false
            }
        })
        .to_string();
        let value = serde_json::to_value(git_commit(&req).unwrap()).unwrap();
        assert_eq!(value["protocol"], PROTOCOL_VERSION);
        assert_eq!(
            value["result"]["invalid"]["code"],
            "GIT_MESSAGE_SUBJECT_MULTILINE"
        );
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ParseDocument {
    text: String,
    #[serde(default)]
    optional: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ParseRequest {
    documents: Vec<ParseDocument>,
}

/// One document's parse: the document, or why it is not one. A document
/// that does not parse is data about that document, not a failed request.
#[derive(Debug, Serialize)]
#[serde(untagged)]
enum ParseOutcome {
    Parsed(okf_engine::ParsedText),
    Invalid { error: String },
}

#[derive(Debug, Serialize)]
pub struct ParseAnswer {
    documents: Vec<ParseOutcome>,
}

/// `__parse`: strict frontmatter, body and digests for each document.
pub fn parse(request: &str) -> Result<Response<ParseAnswer>, serde_json::Error> {
    let request: ParseRequest = serde_json::from_str(request)?;
    let documents = request
        .documents
        .iter()
        .map(
            |document| match okf_engine::parse_text(&document.text, document.optional) {
                Ok(parsed) => ParseOutcome::Parsed(parsed),
                Err(error) => ParseOutcome::Invalid {
                    error: error.to_string(),
                },
            },
        )
        .collect();
    Ok(Ok(ParseAnswer { documents }).into())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
enum GitCommitRequest {
    Parse {
        source: String,
        #[serde(default)]
        require_envelope: bool,
    },
    Format(okf_engine::git_commit::Authored),
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GitCommitAnswer {
    Message(okf_engine::git_commit::CommitMessage),
    Invalid(okf_engine::git_commit::CommitMessageError),
    Text(String),
}

/// `__git-commit`: parse and validate a commit message, or format one.
pub fn git_commit(request: &str) -> Result<Response<GitCommitAnswer>, serde_json::Error> {
    use okf_engine::git_commit::{try_format, validate};
    let answer = match serde_json::from_str(request)? {
        GitCommitRequest::Parse {
            source,
            require_envelope,
        } => match validate(&source, require_envelope) {
            Ok(message) => GitCommitAnswer::Message(message),
            Err(error) => GitCommitAnswer::Invalid(error),
        },
        GitCommitRequest::Format(authored) => match try_format(&authored) {
            Ok(text) => GitCommitAnswer::Text(text),
            Err(error) => GitCommitAnswer::Invalid(error),
        },
    };
    Ok(Ok(answer).into())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiscoverRequest {
    path: PathBuf,
    #[serde(default)]
    exclude: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct DiscoverAnswer {
    /// Every Markdown file a bundle load would read, bundle-relative with
    /// `/` separators, in path order.
    paths: Vec<String>,
}

/// `__discover`: the Markdown files of a bundle, after `.okfignore` and
/// `exclude`, exactly as a load walks them.
pub fn discover(request: &str) -> Result<Response<DiscoverAnswer>, serde_json::Error> {
    let request: DiscoverRequest = serde_json::from_str(request)?;
    let outcome = (|| {
        let root = std::fs::canonicalize(&request.path).map_err(|source| LoadError::Root {
            path: request.path.clone(),
            source,
        })?;
        if !root.is_dir() {
            return Err(LoadError::NotADirectory(root));
        }
        let paths = okf_engine::discover(&root, &request.exclude)?
            .iter()
            .map(|path| {
                okf_engine::BundlePath::new(&root, path).map(okf_engine::BundlePath::into_string)
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(LoadError::Path)?;
        Ok(DiscoverAnswer { paths })
    })()
    .map_err(|error| ProtocolError::from_load(&error));
    Ok(outcome.into())
}
