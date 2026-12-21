//! The commands answered natively, shared by the CLI and MCP.
//!
//! Each returns a typed report; the CLI renders it as sorted, indented JSON
//! and MCP as structured content.

use std::path::{Path, PathBuf};
use std::{fmt, io};

use okf_db::apply::{plan_apply, sugar_sql};
use okf_db::declared::DeclaredSchemaError;
use okf_db::export::{ExportError, ExportOptions, ExportReport, export_bundle};
use okf_db::import::{ImportError, ImportOutcome, TypedImportRequest, import_typed};
use okf_db::infer::{InferError, StarterSchemaPlan, commit_starter_schemas, plan_starter_schemas};
use okf_db::query::{QueryError, QueryOptions, QueryResult, query_bundle};
use okf_db::relational::{RelationalSchemaError, load_relational_schema, validate_relations};
use okf_db::schema::{
    Contract, GraphqlSdl, RefsMode, SchemaError, SchemaOptions, ZodImport, build_contracts,
    render_graphql, render_json_schema, render_zod,
};
use okf_db::typed::TypedTableError;
use okf_engine::check::{
    self, CheckError, CheckReport, Inventory, READ_CONCURRENCY, SpecPolicy, SpecRules,
    check_loaded_with_policy,
};
use okf_engine::format::{FormatReport, FormatTreeError, Skipped, format_tree};
use okf_engine::search::{SearchError, SearchOutput, SearchRequest};
use okf_engine::specs::{
    Collision, Scaffold, ScaffoldPlan, SpecTemplate, SpecTemplateError, commit_scaffold,
    plan_scaffold,
};
use okf_engine::write::{
    ApplyOutcome, ApplyReport, ApplyRequest, ValidationItem, WriteError, apply_commit,
    planning_snapshot,
};
use okf_engine::{ConceptGraph, GraphSummary, LoadError, Severity, load_bundle};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A vector guaranteed to contain at least one element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NonEmpty<T>(Vec<T>);

impl<T> NonEmpty<T> {
    pub fn from_vec(items: Vec<T>) -> Option<Self> {
        (!items.is_empty()).then_some(Self(items))
    }

    pub fn as_slice(&self) -> &[T] {
        &self.0
    }

    pub fn into_vec(self) -> Vec<T> {
        self.0
    }
}

/// Why `check` could not produce a report.
#[derive(Debug)]
pub enum CheckFailure {
    NormativeRequiresSpec,
    Check(CheckError),
    Relational(RelationalSchemaError),
}

impl fmt::Display for CheckFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NormativeRequiresSpec => {
                f.write_str("normative_spec requires require_spec to be set")
            }
            Self::Check(error) => error.fmt(f),
            Self::Relational(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for CheckFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NormativeRequiresSpec => None,
            Self::Check(error) => Some(error),
            Self::Relational(error) => Some(error),
        }
    }
}

impl From<CheckError> for CheckFailure {
    fn from(error: CheckError) -> Self {
        Self::Check(error)
    }
}

/// The validated check options beyond the bundle itself.
#[derive(Debug, Clone, Copy, Default)]
pub struct CheckOptions<'a> {
    pub spec_policy: SpecPolicy<'a>,
    pub classify: bool,
    /// The bundle's relational schema (`okf.schema.sql`), relative to its root.
    pub relational_schema: Option<&'a Path>,
}

impl<'a> CheckOptions<'a> {
    pub fn from_parts(
        require_spec: Option<&'a str>,
        normative_spec: bool,
        classify: bool,
        relational_schema: Option<&'a Path>,
    ) -> Result<Self, CheckFailure> {
        if normative_spec && require_spec.is_none() {
            return Err(CheckFailure::NormativeRequiresSpec);
        }
        let spec_policy = SpecPolicy::from_rules(SpecRules {
            require_spec,
            normative: normative_spec,
        })
        .map_err(CheckError::from)?;
        Ok(Self {
            spec_policy,
            classify,
            relational_schema,
        })
    }
}

pub fn check(
    path: &Path,
    exclude: &[String],
    options: CheckOptions<'_>,
) -> Result<CheckReport, CheckFailure> {
    let data = load_bundle(path, exclude, READ_CONCURRENCY).map_err(CheckError::from)?;
    let mut report = check_loaded_with_policy(&data, options.spec_policy, options.classify)
        .map_err(CheckError::from)?;
    if let Some(relational) = options.relational_schema {
        let schema = load_relational_schema(&Path::new(&data.root).join(relational))
            .map_err(CheckFailure::Relational)?;
        report
            .diagnostics
            .extend(validate_relations(&data, &schema));
        check::order(&mut report.diagnostics);
        report.conformant = !report
            .diagnostics
            .iter()
            .any(|item| item.severity == Severity::Error);
    }
    Ok(report)
}

pub fn inventory(path: &Path, exclude: &[String], digests: bool) -> Result<Inventory, LoadError> {
    let data = load_bundle(path, exclude, READ_CONCURRENCY)?;
    Ok(check::inventory(data, digests))
}

/// The graph summary of a bundle, with its root.
#[derive(Debug, Serialize)]
pub struct GraphReport {
    pub root: String,
    #[serde(flatten)]
    pub summary: GraphSummary,
}

pub fn graph(path: &Path, exclude: &[String]) -> Result<GraphReport, LoadError> {
    let data = load_bundle(path, exclude, READ_CONCURRENCY)?;
    let summary = ConceptGraph::from_bundle(&data).summary();
    Ok(GraphReport {
        root: data.root,
        summary,
    })
}

/// Why `init` could not scaffold.
#[derive(Debug)]
pub enum InitError {
    Load(LoadError),
    SpecTemplate(SpecTemplateError),
    Io(io::Error),
    Infer(InferError),
}

impl fmt::Display for InitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load(error) => error.fmt(f),
            Self::SpecTemplate(error) => error.fmt(f),
            Self::Io(error) => error.fmt(f),
            Self::Infer(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for InitError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Load(error) => Some(error),
            Self::SpecTemplate(error) => Some(error),
            Self::Io(error) => Some(error),
            Self::Infer(error) => Some(error),
        }
    }
}

/// State of the companion starter-schema scaffold when specs collided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockedScaffold {
    Collided(NonEmpty<Collision>),
    HeldBack { would_create: Vec<String> },
}

impl BlockedScaffold {
    fn to_scaffold(&self) -> Scaffold {
        match self {
            Self::Collided(collisions) => Scaffold {
                created: Vec::new(),
                would_create: Vec::new(),
                collisions: collisions.as_slice().to_vec(),
                written: false,
            },
            Self::HeldBack { would_create } => Scaffold {
                created: Vec::new(),
                would_create: would_create.clone(),
                collisions: Vec::new(),
                written: false,
            },
        }
    }
}

/// Which scaffold(s) collided and blocked writing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockedInit {
    SpecsCollided {
        spec_collisions: NonEmpty<Collision>,
        schemas: Option<BlockedScaffold>,
    },
    SchemasCollided {
        spec_would_create: Vec<String>,
        schema_collisions: NonEmpty<Collision>,
    },
}

/// Outcome of `init`: `{"specs": ...}`, plus `"schemas"` with `--infer-schema`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitOutcome {
    Blocked(BlockedInit),
    Previewed {
        spec_would_create: Vec<String>,
        schema_would_create: Option<Vec<String>>,
    },
    Written {
        spec_created: Vec<String>,
        schema_created: Option<Vec<String>>,
    },
}

impl InitOutcome {
    pub fn scaffolds(&self) -> (Scaffold, Option<Scaffold>) {
        match self {
            Self::Blocked(BlockedInit::SpecsCollided {
                spec_collisions,
                schemas,
            }) => (
                Scaffold {
                    created: Vec::new(),
                    would_create: Vec::new(),
                    collisions: spec_collisions.as_slice().to_vec(),
                    written: false,
                },
                schemas.as_ref().map(BlockedScaffold::to_scaffold),
            ),
            Self::Blocked(BlockedInit::SchemasCollided {
                spec_would_create,
                schema_collisions,
            }) => (
                Scaffold {
                    created: Vec::new(),
                    would_create: spec_would_create.clone(),
                    collisions: Vec::new(),
                    written: false,
                },
                Some(Scaffold {
                    created: Vec::new(),
                    would_create: Vec::new(),
                    collisions: schema_collisions.as_slice().to_vec(),
                    written: false,
                }),
            ),
            Self::Previewed {
                spec_would_create,
                schema_would_create,
            } => (
                Scaffold {
                    created: Vec::new(),
                    would_create: spec_would_create.clone(),
                    collisions: Vec::new(),
                    written: false,
                },
                schema_would_create.as_ref().map(|would_create| Scaffold {
                    created: Vec::new(),
                    would_create: would_create.clone(),
                    collisions: Vec::new(),
                    written: false,
                }),
            ),
            Self::Written {
                spec_created,
                schema_created,
            } => (
                Scaffold {
                    created: spec_created.clone(),
                    would_create: Vec::new(),
                    collisions: Vec::new(),
                    written: true,
                },
                schema_created.as_ref().map(|created| Scaffold {
                    created: created.clone(),
                    would_create: Vec::new(),
                    collisions: Vec::new(),
                    written: true,
                }),
            ),
        }
    }

    /// Whether a derived-path collision blocked the scaffold.
    pub const fn collided(&self) -> bool {
        matches!(self, Self::Blocked(_))
    }
}

impl Serialize for InitOutcome {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let (specs, schemas) = self.scaffolds();
        let len = 1 + usize::from(schemas.is_some());
        let mut state = serializer.serialize_struct("InitOutcome", len)?;
        state.serialize_field("specs", &specs)?;
        if let Some(schemas) = schemas {
            state.serialize_field("schemas", &schemas)?;
        }
        state.end()
    }
}

/// Plan, or with `write` create, a stub for every type in use lacking a
/// spec and, with `infer_schema`, a starter `.schema.sql` for every type
/// lacking a declaration. Both read one load of the bundle and check both
/// collision lists before writing either.
pub fn init(
    path: &Path,
    exclude: &[String],
    spec_template: &str,
    write: bool,
    infer_schema: bool,
) -> Result<InitOutcome, InitError> {
    let template = SpecTemplate::new(spec_template).map_err(InitError::SpecTemplate)?;
    let data = load_bundle(path, exclude, READ_CONCURRENCY).map_err(InitError::Load)?;
    let root = Path::new(&data.root);
    let types = data.concepts.iter().map(|c| c.concept_type.as_str());
    let specs_plan = plan_scaffold(root, types, template);
    let schemas_plan = infer_schema
        .then(|| plan_starter_schemas(&data, template))
        .transpose()
        .map_err(InitError::Infer)?;

    let (spec_ready, spec_collisions) = match specs_plan {
        ScaffoldPlan::Blocked(collisions) => match NonEmpty::from_vec(collisions) {
            Some(non_empty) => (Vec::new(), Some(non_empty)),
            None => (Vec::new(), None),
        },
        ScaffoldPlan::Ready(items) => (items, None),
    };
    let (schema_ready, schema_collisions) = match schemas_plan {
        Some(StarterSchemaPlan::Blocked(collisions)) => {
            (Some(Vec::new()), NonEmpty::from_vec(collisions))
        }
        Some(StarterSchemaPlan::Ready(items)) => (Some(items), None),
        None => (None, None),
    };

    if let Some(spec_collisions) = spec_collisions {
        let schemas = match (schema_collisions, schema_ready) {
            (Some(collisions), _) => Some(BlockedScaffold::Collided(collisions)),
            (None, Some(items)) => Some(BlockedScaffold::HeldBack {
                would_create: items.into_iter().map(|(relative, _)| relative).collect(),
            }),
            (None, None) => None,
        };
        return Ok(InitOutcome::Blocked(BlockedInit::SpecsCollided {
            spec_collisions,
            schemas,
        }));
    }
    if let Some(schema_collisions) = schema_collisions {
        return Ok(InitOutcome::Blocked(BlockedInit::SchemasCollided {
            spec_would_create: spec_ready.into_iter().map(|(_, path)| path).collect(),
            schema_collisions,
        }));
    }
    if !write {
        return Ok(InitOutcome::Previewed {
            spec_would_create: spec_ready.into_iter().map(|(_, path)| path).collect(),
            schema_would_create: schema_ready
                .map(|items| items.into_iter().map(|(relative, _)| relative).collect()),
        });
    }

    let specs =
        commit_scaffold(root, ScaffoldPlan::Ready(spec_ready), true).map_err(InitError::Io)?;
    let schema_created = match schema_ready {
        Some(items) => match commit_starter_schemas(root, StarterSchemaPlan::Ready(items), true) {
            Ok(scaffold) => Some(scaffold.created),
            Err(error) => {
                for relative in &specs.created {
                    let _ = std::fs::remove_file(root.join(relative));
                }
                return Err(InitError::Infer(error));
            }
        },
        None => None,
    };
    Ok(InitOutcome::Written {
        spec_created: specs.created,
        schema_created,
    })
}

/// What `okf-parser duckdb` answers. Refusing to replace existing tables is
/// an answer the caller can act on, not a failure.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum ExportAnswer {
    Exported(ExportReport),
    Refused {
        error: String,
        schema: String,
        existing_tables: Vec<String>,
    },
}

impl ExportAnswer {
    pub fn refused(&self) -> bool {
        matches!(self, Self::Refused { .. })
    }
}

/// Why `commands::export` failed (excluding table collisions, which are returned
/// as [`ExportAnswer::Refused`]).
#[derive(Debug)]
pub enum ExportFailure {
    InvalidSchema(String),
    Load(LoadError),
    SpecTemplate(SpecTemplateError),
    Declared(DeclaredSchemaError),
    Typed(TypedTableError),
    Db(Box<dyn std::error::Error + Send + Sync>),
}

impl fmt::Display for ExportFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSchema(schema) => ExportError::InvalidSchema(schema.clone()).fmt(f),
            Self::Load(error) => error.fmt(f),
            Self::SpecTemplate(error) => error.fmt(f),
            Self::Declared(error) => error.fmt(f),
            Self::Typed(error) => error.fmt(f),
            Self::Db(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ExportFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidSchema(_) => None,
            Self::Load(error) => Some(error),
            Self::SpecTemplate(error) => Some(error),
            Self::Declared(error) => Some(error),
            Self::Typed(error) => Some(error),
            Self::Db(error) => Some(error.as_ref()),
        }
    }
}

/// `okf-parser duckdb`: the bundle as tables in a DuckDB database.
pub fn export(path: &Path, options: &ExportOptions<'_>) -> Result<ExportAnswer, ExportFailure> {
    match export_bundle(path, options) {
        Ok(report) => Ok(ExportAnswer::Exported(report)),
        Err(ExportError::Collision { schema, tables }) => {
            let error = ExportError::Collision {
                schema: schema.clone(),
                tables: tables.clone(),
            };
            Ok(ExportAnswer::Refused {
                error: error.to_string(),
                schema,
                existing_tables: tables,
            })
        }
        Err(ExportError::InvalidSchema(schema)) => Err(ExportFailure::InvalidSchema(schema)),
        Err(ExportError::Load(error)) => Err(ExportFailure::Load(error)),
        Err(ExportError::SpecTemplate(error)) => Err(ExportFailure::SpecTemplate(error)),
        Err(ExportError::Declared(error)) => Err(ExportFailure::Declared(error)),
        Err(ExportError::Typed(error)) => Err(ExportFailure::Typed(error)),
        Err(ExportError::Db(error)) => Err(ExportFailure::Db(Box::new(error))),
    }
}

/// Why `sql` produced no rows.
#[derive(Debug)]
pub enum SqlError {
    Load(LoadError),
    Query(QueryError),
}

impl fmt::Display for SqlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load(error) => error.fmt(f),
            Self::Query(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SqlError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Load(error) => Some(error),
            Self::Query(error) => Some(error),
        }
    }
}

/// `okf-parser sql`: one read-only query over the bundle at `path`.
pub fn sql(
    path: &Path,
    exclude: &[String],
    query: &str,
    options: QueryOptions<'_>,
) -> Result<QueryResult, SqlError> {
    let data = load_bundle(path, exclude, READ_CONCURRENCY).map_err(SqlError::Load)?;
    query_bundle(&data, query, options).map_err(SqlError::Query)
}

/// The mutation requested of `apply`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplySpec {
    Sql(String),
    ReplaceField {
        type_name: String,
        field: String,
        from: String,
        to: String,
    },
}

impl ApplySpec {
    pub fn from_parts(
        sql: Option<String>,
        type_name: Option<String>,
        field: Option<String>,
        from: Option<String>,
        to: Option<String>,
    ) -> Result<Self, ApplyFailure> {
        match (sql, type_name, field, from, to) {
            (Some(sql), None, None, None, None) => {
                if sql.trim().is_empty() {
                    return Err(ApplyFailure::Request("sql must not be empty"));
                }
                Ok(Self::Sql(sql))
            }
            (Some(_), ..) => Err(ApplyFailure::Request(
                "cannot specify both sql and type/field/from/to shorthand",
            )),
            (None, Some(type_name), Some(field), Some(from), Some(to)) => {
                if type_name.trim().is_empty() {
                    return Err(ApplyFailure::Request("type must not be empty"));
                }
                if field.trim().is_empty() {
                    return Err(ApplyFailure::Request("field must not be empty"));
                }
                Ok(Self::ReplaceField {
                    type_name,
                    field,
                    from,
                    to,
                })
            }
            (None, ..) => Err(ApplyFailure::Request(
                "either --sql, or --type/--field/--from/--to together, are required",
            )),
        }
    }

    pub fn into_sql(self) -> String {
        match self {
            Self::Sql(sql) => sql,
            Self::ReplaceField {
                type_name,
                field,
                from,
                to,
            } => sugar_sql(&type_name, &field, &from, &to),
        }
    }
}

/// Whether `apply` only previews or commits changes to disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteMode {
    Preview,
    Commit {
        expected_preview_token: Option<String>,
    },
}

impl WriteMode {
    pub fn from_parts(
        write: bool,
        expected_preview_token: Option<String>,
    ) -> Result<Self, ApplyFailure> {
        match (write, expected_preview_token) {
            (false, Some(_)) => Err(ApplyFailure::Request(
                "expected_preview_token requires write=true",
            )),
            (false, None) => Ok(Self::Preview),
            (true, expected_preview_token) => Ok(Self::Commit {
                expected_preview_token,
            }),
        }
    }
}

/// Validated `apply` request ready for execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedApplyRequest {
    pub path: PathBuf,
    pub spec: ApplySpec,
    pub exclude: Vec<String>,
    pub spec_template: Option<String>,
    pub mode: WriteMode,
}

/// Wire input for `__apply`: `sql`, or the `type`/`field`/`from`/`to` shorthand
/// for one `UPDATE`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyInput {
    pub path: std::path::PathBuf,
    #[serde(default)]
    pub sql: Option<String>,
    #[serde(default, rename = "type")]
    pub type_name: Option<String>,
    #[serde(default)]
    pub field: Option<String>,
    #[serde(default, rename = "from")]
    pub from_value: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub spec_template: Option<String>,
    #[serde(default)]
    pub write: bool,
    #[serde(default)]
    pub expected_preview_token: Option<String>,
}

impl TryFrom<ApplyInput> for TypedApplyRequest {
    type Error = ApplyFailure;

    fn try_from(input: ApplyInput) -> Result<Self, Self::Error> {
        let spec = ApplySpec::from_parts(
            input.sql,
            input.type_name,
            input.field,
            input.from_value,
            input.to,
        )?;
        let mode = WriteMode::from_parts(input.write, input.expected_preview_token)?;
        Ok(Self {
            path: input.path,
            spec,
            exclude: input.exclude,
            spec_template: input.spec_template,
            mode,
        })
    }
}

/// Why `apply` could not even try.
#[derive(Debug)]
pub enum ApplyFailure {
    Request(&'static str),
    Write(WriteError),
}

impl fmt::Display for ApplyFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request(message) => f.write_str(message),
            Self::Write(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ApplyFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Request(_) => None,
            Self::Write(error) => Some(error),
        }
    }
}

/// Typed `apply` answer serializing to the exact v1 JSON wire shape. A plan
/// the script could not produce, or a commit the engine refused, is an answer
/// with `error`.
#[derive(Debug, PartialEq, Eq)]
pub enum ApplyAnswer {
    PlanFailed { error: String },
    Executed(ApplyReport),
}

impl ApplyAnswer {
    pub const fn succeeded(&self) -> bool {
        matches!(
            self,
            Self::Executed(ApplyReport {
                outcome: ApplyOutcome::Unchanged
                    | ApplyOutcome::Previewed(_)
                    | ApplyOutcome::Written(_),
                ..
            })
        )
    }
}

impl From<ApplyReport> for ApplyAnswer {
    fn from(report: ApplyReport) -> Self {
        Self::Executed(report)
    }
}

impl Serialize for ApplyAnswer {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let empty_paths: &[String] = &[];
        let empty_validation: &[ValidationItem] = &[];
        let (
            changed_paths,
            skipped_paths,
            succeeded,
            written,
            validation,
            conflict_paths,
            error,
            preview_token,
        ) = match self {
            Self::PlanFailed { error } => (
                empty_paths,
                empty_paths,
                false,
                false,
                empty_validation,
                empty_paths,
                Some(error.as_str()),
                None,
            ),
            Self::Executed(report) => {
                let token = report.preview_token.as_deref();
                match &report.outcome {
                    ApplyOutcome::Unchanged => (
                        empty_paths,
                        empty_paths,
                        true,
                        false,
                        empty_validation,
                        empty_paths,
                        None,
                        token,
                    ),
                    ApplyOutcome::Replanned => (
                        empty_paths,
                        empty_paths,
                        false,
                        false,
                        empty_validation,
                        empty_paths,
                        Some("the bundle changed while apply was planning it"),
                        token,
                    ),
                    ApplyOutcome::Lossy(paths) => (
                        empty_paths,
                        paths.as_slice(),
                        false,
                        false,
                        empty_validation,
                        empty_paths,
                        Some("one or more matched documents cannot round-trip losslessly"),
                        token,
                    ),
                    ApplyOutcome::TokenMismatch(paths) => (
                        paths.as_slice(),
                        empty_paths,
                        false,
                        false,
                        empty_validation,
                        paths.as_slice(),
                        Some("apply candidate no longer matches the reviewed preview"),
                        token,
                    ),
                    ApplyOutcome::Previewed(paths) => (
                        paths.as_slice(),
                        empty_paths,
                        true,
                        false,
                        empty_validation,
                        empty_paths,
                        None,
                        token,
                    ),
                    ApplyOutcome::Written(paths) => (
                        paths.as_slice(),
                        empty_paths,
                        true,
                        true,
                        empty_validation,
                        empty_paths,
                        None,
                        token,
                    ),
                    ApplyOutcome::Invalid(items) => (
                        empty_paths,
                        empty_paths,
                        false,
                        false,
                        items.as_slice(),
                        empty_paths,
                        Some("candidate bundle introduces new normative diagnostics"),
                        token,
                    ),
                    ApplyOutcome::Conflict(paths) => (
                        empty_paths,
                        empty_paths,
                        false,
                        false,
                        empty_validation,
                        paths.as_slice(),
                        Some("the bundle changed since apply validated it"),
                        token,
                    ),
                }
            }
        };

        let len = 6 + usize::from(error.is_some()) + usize::from(preview_token.is_some());
        let mut state = serializer.serialize_struct("ApplyAnswer", len)?;
        state.serialize_field("changed_paths", changed_paths)?;
        state.serialize_field("skipped_paths", skipped_paths)?;
        state.serialize_field("succeeded", &succeeded)?;
        state.serialize_field("written", &written)?;
        state.serialize_field("validation", validation)?;
        state.serialize_field("conflict_paths", conflict_paths)?;
        if let Some(error) = error {
            state.serialize_field("error", error)?;
        }
        if let Some(preview_token) = preview_token {
            state.serialize_field("preview_token", preview_token)?;
        }
        state.end()
    }
}

/// `okf-parser apply`: run the script over a snapshot of the bundle, read the
/// changes back from the final tables, and preview or commit them.
pub fn apply(request: TypedApplyRequest) -> Result<ApplyAnswer, ApplyFailure> {
    let sql = request.spec.into_sql();
    let snapshot =
        planning_snapshot(&request.path, &request.exclude).map_err(ApplyFailure::Write)?;
    let changes = match plan_apply(
        Path::new(&snapshot.root),
        &snapshot.concepts,
        &sql,
        request.spec_template.as_deref(),
    ) {
        Ok(changes) => changes,
        Err(error) => {
            return Ok(ApplyAnswer::PlanFailed {
                error: error.to_string(),
            });
        }
    };
    let (write, expected_preview_token) = match request.mode {
        WriteMode::Preview => (false, None),
        WriteMode::Commit {
            expected_preview_token,
        } => (true, expected_preview_token),
    };
    let request = ApplyRequest {
        path: request.path,
        exclude: request.exclude,
        spec_template: request.spec_template,
        sql,
        snapshot_digest: snapshot.digest,
        changes,
        expected_preview_token,
        write,
    };
    apply_commit(&request)
        .map(ApplyAnswer::from)
        .map_err(ApplyFailure::Write)
}

/// Whether the caller, not the environment, is at fault for a load failure.
pub fn load_is_request(error: &LoadError) -> bool {
    !matches!(error, LoadError::Walk(_) | LoadError::ThreadPool(_))
}

/// `value` with every object's keys in sorted order, whatever map type
/// `serde_json` was built with; the CLI's output contract.
pub fn sorted(value: Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().collect();
            entries.sort_by(|(a, _), (b, _)| a.cmp(b));
            Value::Object(entries.into_iter().map(|(k, v)| (k, sorted(v))).collect())
        }
        Value::Array(values) => Value::Array(values.into_iter().map(sorted).collect()),
        other => other,
    }
}

/// Why a format check did not pass cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UncleanCheck {
    NeedsRewrite {
        changed_paths: NonEmpty<String>,
    },
    SkippedOnly {
        skipped: NonEmpty<Skipped>,
    },
    NeedsRewriteAndSkipped {
        changed_paths: NonEmpty<String>,
        skipped: NonEmpty<Skipped>,
    },
}

/// What formatting found and did; `clean`, `succeeded`, and `written` are
/// derived from this state during serialization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormatOutcome {
    CheckedClean,
    CheckedUnclean(UncleanCheck),
    WrittenClean,
    WrittenChanged {
        changed_paths: NonEmpty<String>,
    },
    WriteSkipped {
        changed_paths: Vec<String>,
        skipped: NonEmpty<Skipped>,
    },
}

/// `okf-parser format`: what the formatter found and did, with its verdicts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatAnswer {
    pub markdown_count: usize,
    pub outcome: FormatOutcome,
}

impl FormatAnswer {
    pub const fn succeeded(&self) -> bool {
        matches!(
            self.outcome,
            FormatOutcome::CheckedClean
                | FormatOutcome::WrittenClean
                | FormatOutcome::WrittenChanged { .. }
        )
    }
}

impl Serialize for FormatAnswer {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let empty_paths: &[String] = &[];
        let empty_skipped: &[Skipped] = &[];
        let (clean, changed_paths, skipped, succeeded, written): (
            bool,
            &[String],
            &[Skipped],
            bool,
            bool,
        ) = match &self.outcome {
            FormatOutcome::CheckedClean => (true, empty_paths, empty_skipped, true, false),
            FormatOutcome::CheckedUnclean(UncleanCheck::NeedsRewrite { changed_paths }) => {
                (false, changed_paths.as_slice(), empty_skipped, false, false)
            }
            FormatOutcome::CheckedUnclean(UncleanCheck::SkippedOnly { skipped }) => {
                (false, empty_paths, skipped.as_slice(), false, false)
            }
            FormatOutcome::CheckedUnclean(UncleanCheck::NeedsRewriteAndSkipped {
                changed_paths,
                skipped,
            }) => (
                false,
                changed_paths.as_slice(),
                skipped.as_slice(),
                false,
                false,
            ),
            FormatOutcome::WrittenClean => (true, empty_paths, empty_skipped, true, true),
            FormatOutcome::WrittenChanged { changed_paths } => {
                (false, changed_paths.as_slice(), empty_skipped, true, true)
            }
            FormatOutcome::WriteSkipped {
                changed_paths,
                skipped,
            } => (
                false,
                changed_paths.as_slice(),
                skipped.as_slice(),
                false,
                true,
            ),
        };
        let mut state = serializer.serialize_struct("FormatAnswer", 6)?;
        state.serialize_field("markdown_count", &self.markdown_count)?;
        state.serialize_field("clean", &clean)?;
        state.serialize_field("changed_paths", changed_paths)?;
        state.serialize_field("skipped", skipped)?;
        state.serialize_field("succeeded", &succeeded)?;
        state.serialize_field("written", &written)?;
        state.end()
    }
}

impl From<FormatReport> for FormatAnswer {
    fn from(report: FormatReport) -> Self {
        let changed = NonEmpty::from_vec(report.changed_paths);
        let skipped = NonEmpty::from_vec(report.skipped);
        let outcome = match (report.written, changed, skipped) {
            (false, None, None) => FormatOutcome::CheckedClean,
            (false, Some(changed_paths), None) => {
                FormatOutcome::CheckedUnclean(UncleanCheck::NeedsRewrite { changed_paths })
            }
            (false, None, Some(skipped)) => {
                FormatOutcome::CheckedUnclean(UncleanCheck::SkippedOnly { skipped })
            }
            (false, Some(changed_paths), Some(skipped)) => {
                FormatOutcome::CheckedUnclean(UncleanCheck::NeedsRewriteAndSkipped {
                    changed_paths,
                    skipped,
                })
            }
            (true, None, None) => FormatOutcome::WrittenClean,
            (true, Some(changed_paths), None) => FormatOutcome::WrittenChanged { changed_paths },
            (true, changed_paths, Some(skipped)) => FormatOutcome::WriteSkipped {
                changed_paths: changed_paths.map(NonEmpty::into_vec).unwrap_or_default(),
                skipped,
            },
        };
        Self {
            markdown_count: report.markdown_count,
            outcome,
        }
    }
}

/// `okf-parser format`: check, or with `write` rewrite, the canonical form.
pub fn format(
    path: &Path,
    exclude: &[String],
    write: bool,
) -> Result<FormatAnswer, FormatTreeError> {
    format_tree(path, exclude, write).map(FormatAnswer::from)
}

/// `okf-parser import`: plan, and with `write` perform, one typed import.
pub fn import(request: &TypedImportRequest<'_>) -> Result<ImportOutcome, ImportError> {
    import_typed(request)
}

/// Whether an import outcome is blocked by duplicate ids or conflicts.
pub const fn import_blocked(outcome: &ImportOutcome) -> bool {
    matches!(
        outcome,
        ImportOutcome::BlockedDuplicates { .. } | ImportOutcome::BlockedConflicts { .. }
    )
}

/// What `okf-parser schema` renders.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum SchemaFormat {
    #[default]
    Json,
    Zod,
    Pydantic,
    Graphql,
}

/// Optional relational schema reference configuration for schema export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelationalSpec {
    None,
    Schema { path: String, refs: RefsMode },
}

impl RelationalSpec {
    pub fn from_parts(
        relational_schema: Option<String>,
        refs: Option<RefsMode>,
    ) -> Result<Self, SchemaFailure> {
        match (relational_schema, refs) {
            (Some(path), refs) => Ok(Self::Schema {
                path,
                refs: refs.unwrap_or_default(),
            }),
            (None, Some(RefsMode::Embed)) => Err(SchemaFailure::Schema(SchemaError::Export(
                "--refs=embed needs a relational schema to know what to embed".to_owned(),
            ))),
            (None, None | Some(RefsMode::Key)) => Ok(Self::None),
        }
    }

    fn into_parts(self) -> (Option<String>, RefsMode) {
        match self {
            Self::None => (None, RefsMode::Key),
            Self::Schema { path, refs } => (Some(path), refs),
        }
    }
}

/// Options shared across every schema target.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SchemaCommonOptions {
    pub exclude: Vec<String>,
    pub infer_types: bool,
    pub casts: Vec<String>,
    pub spec_template: Option<String>,
}

/// Validated rendered target (excludes raw contracts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderTarget {
    Json {
        relational: RelationalSpec,
    },
    Zod {
        zod_import: ZodImport,
        relational: RelationalSpec,
    },
    Pydantic {
        relational: RelationalSpec,
    },
    Graphql,
}

impl RenderTarget {
    pub fn from_parts(
        format: SchemaFormat,
        zod_import: Option<ZodImport>,
        relational_schema: Option<String>,
        refs: Option<RefsMode>,
    ) -> Result<Self, SchemaFailure> {
        if format == SchemaFormat::Graphql {
            if zod_import.is_some() {
                return Err(SchemaFailure::Schema(SchemaError::Export(
                    "--zod-import is only valid for Zod schema output".to_owned(),
                )));
            }
            if relational_schema.is_some() {
                return Err(SchemaFailure::Schema(SchemaError::Export(
                    "GraphQL schema export does not accept --relational-schema".to_owned(),
                )));
            }
            if let Some(mode) = refs {
                let message = match mode {
                    RefsMode::Embed => "GraphQL schema export does not accept --refs=embed",
                    RefsMode::Key => "GraphQL schema export does not accept --refs",
                };
                return Err(SchemaFailure::Schema(SchemaError::Export(
                    message.to_owned(),
                )));
            }
            return Ok(Self::Graphql);
        }
        if format != SchemaFormat::Zod && zod_import.is_some() {
            return Err(SchemaFailure::Schema(SchemaError::Export(
                "--zod-import is only valid for Zod schema output".to_owned(),
            )));
        }
        let relational = RelationalSpec::from_parts(relational_schema, refs)?;
        Ok(match format {
            SchemaFormat::Json => Self::Json { relational },
            SchemaFormat::Zod => Self::Zod {
                zod_import: zod_import.unwrap_or_default(),
                relational,
            },
            SchemaFormat::Pydantic => Self::Pydantic { relational },
            SchemaFormat::Graphql => unreachable!("handled before RelationalSpec::from_parts"),
        })
    }
}

/// Validated target of a `schema` invocation (raw contracts or one rendering).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaTarget {
    Contracts { relational: RelationalSpec },
    Render(RenderTarget),
}

impl SchemaTarget {
    pub fn from_contracts_parts(
        zod_import: Option<ZodImport>,
        relational_schema: Option<String>,
        refs: Option<RefsMode>,
    ) -> Result<Self, SchemaFailure> {
        if zod_import.is_some() {
            return Err(SchemaFailure::Schema(SchemaError::Export(
                "--zod-import is only valid for Zod schema output".to_owned(),
            )));
        }
        Ok(Self::Contracts {
            relational: RelationalSpec::from_parts(relational_schema, refs)?,
        })
    }
}

/// Validated plan for rendering a schema (CLI and MCP).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderSchemaPlan {
    pub common: SchemaCommonOptions,
    pub target: RenderTarget,
}

/// Validated plan for any schema request (protocol).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaPlan {
    pub common: SchemaCommonOptions,
    pub target: SchemaTarget,
}

/// A rendered schema (never raw contracts).
#[derive(Debug)]
pub enum RenderedSchema {
    Json(Value),
    Zod(String),
    Pydantic(String),
    Graphql {
        sdl: GraphqlSdl,
        contracts: Vec<Contract>,
    },
}

/// Raw contracts or one rendered schema.
#[derive(Debug)]
pub enum SchemaAnswer {
    Contracts(Vec<Contract>),
    Rendered(RenderedSchema),
}

/// Why no schema was rendered.
#[derive(Debug)]
pub enum SchemaFailure {
    Schema(SchemaError),
    /// The Python shell could not render Pydantic source.
    Python(io::Error),
}

impl fmt::Display for SchemaFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Schema(error) => error.fmt(f),
            Self::Python(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SchemaFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Schema(error) => Some(error),
            Self::Python(error) => Some(error),
        }
    }
}

fn build_schema_options(
    common: &SchemaCommonOptions,
    relational: &RelationalSpec,
) -> SchemaOptions {
    let (relational_schema, refs) = relational.clone().into_parts();
    SchemaOptions {
        exclude: common.exclude.clone(),
        infer_types: common.infer_types,
        casts: common.casts.clone(),
        spec_template: common.spec_template.clone(),
        relational_schema,
        refs,
    }
}

/// `okf-parser schema`: render one validated schema target.
pub fn render_schema(
    path: &Path,
    plan: &RenderSchemaPlan,
) -> Result<RenderedSchema, SchemaFailure> {
    let failed = SchemaFailure::Schema;
    let relational = match &plan.target {
        RenderTarget::Json { relational }
        | RenderTarget::Zod { relational, .. }
        | RenderTarget::Pydantic { relational } => relational,
        RenderTarget::Graphql => &RelationalSpec::None,
    };
    let options = build_schema_options(&plan.common, relational);
    let contracts = build_contracts(path, &options).map_err(failed)?;
    Ok(match &plan.target {
        RenderTarget::Json { .. } => {
            let root = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            RenderedSchema::Json(render_json_schema(
                &root.display().to_string(),
                &contracts,
                options.infer_types,
                &options.casts,
            ))
        }
        RenderTarget::Zod { zod_import, .. } => {
            RenderedSchema::Zod(render_zod(&contracts, *zod_import).map_err(failed)?)
        }
        RenderTarget::Graphql => {
            let sdl = render_graphql(&contracts).map_err(failed)?;
            RenderedSchema::Graphql { sdl, contracts }
        }
        RenderTarget::Pydantic { .. } => {
            let contracts = serde_json::to_value(&contracts)
                .map_err(|error| SchemaFailure::Python(io::Error::other(error.to_string())))?;
            RenderedSchema::Pydantic(
                crate::python::render_pydantic(&contracts).map_err(SchemaFailure::Python)?,
            )
        }
    })
}

/// `okf-parser __schema`: compile raw contracts or render one validated target.
pub fn schema_plan(path: &Path, plan: &SchemaPlan) -> Result<SchemaAnswer, SchemaFailure> {
    match &plan.target {
        SchemaTarget::Contracts { relational } => {
            let options = build_schema_options(&plan.common, relational);
            let contracts = build_contracts(path, &options).map_err(SchemaFailure::Schema)?;
            Ok(SchemaAnswer::Contracts(contracts))
        }
        SchemaTarget::Render(target) => {
            let render_plan = RenderSchemaPlan {
                common: plan.common.clone(),
                target: target.clone(),
            };
            render_schema(path, &render_plan).map(SchemaAnswer::Rendered)
        }
    }
}

/// Why `search` found nothing to answer.
#[derive(Debug)]
pub enum SearchFailure {
    Load(LoadError),
    Search(SearchError),
}

impl fmt::Display for SearchFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load(error) => error.fmt(f),
            Self::Search(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SearchFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Load(error) => Some(error),
            Self::Search(error) => Some(error),
        }
    }
}

/// `okf-parser search`: rank the body lines of the bundle at `path`.
pub fn search(
    path: &Path,
    exclude: &[String],
    request: &SearchRequest<'_>,
) -> Result<SearchOutput, SearchFailure> {
    let data = load_bundle(path, exclude, READ_CONCURRENCY).map_err(SearchFailure::Load)?;
    okf_engine::search::search(&data.concepts, request).map_err(SearchFailure::Search)
}

/// Render a report the way the CLI always has: indented JSON, sorted keys.
pub fn render(report: &impl Serialize) -> serde_json::Result<String> {
    let mut text = serde_json::to_string_pretty(&sorted(serde_json::to_value(report)?))?;
    text.push('\n');
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "okf-commands-{name}-{}-{unique}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn rendering_sorts_keys_at_every_level() {
        let report = serde_json::json!({"b": [{"z": 1, "a": 2}], "a": "é"});
        assert_eq!(
            render(&report).unwrap(),
            "{\n  \"a\": \"é\",\n  \"b\": [\n    {\n      \"a\": 2,\n      \"z\": 1\n    }\n  ]\n}\n"
        );
    }

    #[test]
    fn init_write_infer_schema_with_collision_writes_zero_files() {
        let dir = TempDir::new("init-collision");
        std::fs::write(
            dir.0.join("a.md"),
            "---\ntype: Revisao Ciencia\ncount: \"1\"\n---\n",
        )
        .unwrap();
        std::fs::write(
            dir.0.join("b.md"),
            "---\ntype: Revisão Ciência\ncount: \"2\"\n---\n",
        )
        .unwrap();
        std::fs::write(dir.0.join("c.md"), "---\ntype: Note\ncount: \"3\"\n---\n").unwrap();

        let outcome = init(&dir.0, &[], "docs/{slug}.md", true, true).unwrap();
        assert!(outcome.collided());
        let (specs, schemas) = outcome.scaffolds();
        let schemas = schemas.expect("infer_schema=true produces schemas scaffold");
        assert!(!specs.collisions.is_empty());
        assert!(!schemas.collisions.is_empty());
        assert!(specs.created.is_empty());
        assert!(schemas.created.is_empty());
        assert!(!specs.written);
        assert!(!schemas.written);
        assert!(
            !dir.0.join("docs").exists(),
            "collision must leave zero scaffold files or directories on disk"
        );
    }

    #[test]
    fn check_rejects_normative_spec_without_require_spec() {
        let err = CheckOptions::from_parts(None, true, false, None).unwrap_err();
        assert!(matches!(err, CheckFailure::NormativeRequiresSpec));
    }

    #[test]
    fn apply_spec_and_write_mode_reject_invalid_combinations() {
        let both = ApplySpec::from_parts(
            Some("UPDATE Note SET status = 'done'".into()),
            Some("Note".into()),
            None,
            None,
            None,
        );
        assert!(matches!(both, Err(ApplyFailure::Request(_))));

        let partial =
            ApplySpec::from_parts(None, Some("Note".into()), None, None, Some("done".into()));
        assert!(matches!(partial, Err(ApplyFailure::Request(_))));

        let empty = ApplySpec::from_parts(None, None, None, None, None);
        assert!(matches!(empty, Err(ApplyFailure::Request(_))));

        let blank_sql = ApplySpec::from_parts(Some("   ".into()), None, None, None, None);
        assert!(matches!(blank_sql, Err(ApplyFailure::Request(_))));

        let blank_type = ApplySpec::from_parts(
            None,
            Some("".into()),
            Some("status".into()),
            Some("a".into()),
            Some("b".into()),
        );
        assert!(matches!(blank_type, Err(ApplyFailure::Request(_))));

        let token_without_write = WriteMode::from_parts(false, Some("tok".into()));
        assert!(matches!(token_without_write, Err(ApplyFailure::Request(_))));
    }

    #[test]
    fn schema_rejects_invalid_target_option_combinations() {
        let graphql_with_rel = RenderTarget::from_parts(
            SchemaFormat::Graphql,
            None,
            Some("okf.schema.sql".into()),
            None,
        )
        .unwrap_err();
        assert_eq!(
            graphql_with_rel.to_string(),
            "GraphQL schema export does not accept --relational-schema"
        );

        let graphql_with_embed =
            RenderTarget::from_parts(SchemaFormat::Graphql, None, None, Some(RefsMode::Embed))
                .unwrap_err();
        assert_eq!(
            graphql_with_embed.to_string(),
            "GraphQL schema export does not accept --refs=embed"
        );

        let graphql_with_key =
            RenderTarget::from_parts(SchemaFormat::Graphql, None, None, Some(RefsMode::Key))
                .unwrap_err();
        assert_eq!(
            graphql_with_key.to_string(),
            "GraphQL schema export does not accept --refs"
        );

        let json_with_astro =
            RenderTarget::from_parts(SchemaFormat::Json, Some(ZodImport::Astro), None, None)
                .unwrap_err();
        assert!(matches!(
            json_with_astro,
            SchemaFailure::Schema(SchemaError::Export(_))
        ));

        let json_with_zod =
            RenderTarget::from_parts(SchemaFormat::Json, Some(ZodImport::Zod), None, None)
                .unwrap_err();
        assert!(matches!(
            json_with_zod,
            SchemaFailure::Schema(SchemaError::Export(_))
        ));

        let embed_without_rel =
            RenderTarget::from_parts(SchemaFormat::Json, None, None, Some(RefsMode::Embed))
                .unwrap_err();
        assert_eq!(
            embed_without_rel.to_string(),
            "--refs=embed needs a relational schema to know what to embed"
        );
    }

    #[test]
    fn format_answer_derives_flags_from_outcome() {
        let clean = serde_json::to_value(FormatAnswer {
            markdown_count: 2,
            outcome: FormatOutcome::CheckedClean,
        })
        .unwrap();
        assert_eq!(
            clean,
            serde_json::json!({
                "markdown_count": 2,
                "clean": true,
                "changed_paths": [],
                "skipped": [],
                "succeeded": true,
                "written": false
            })
        );

        let dirty = serde_json::to_value(FormatAnswer {
            markdown_count: 1,
            outcome: FormatOutcome::CheckedUnclean(UncleanCheck::NeedsRewrite {
                changed_paths: NonEmpty::from_vec(vec!["a.md".into()]).unwrap(),
            }),
        })
        .unwrap();
        assert_eq!(dirty["clean"], false);
        assert_eq!(dirty["succeeded"], false);
        assert_eq!(dirty["written"], false);

        let written_clean = serde_json::to_value(FormatAnswer {
            markdown_count: 1,
            outcome: FormatOutcome::WrittenClean,
        })
        .unwrap();
        assert_eq!(written_clean["clean"], true);
        assert_eq!(written_clean["succeeded"], true);
        assert_eq!(written_clean["written"], true);

        let written = serde_json::to_value(FormatAnswer {
            markdown_count: 1,
            outcome: FormatOutcome::WrittenChanged {
                changed_paths: NonEmpty::from_vec(vec!["a.md".into()]).unwrap(),
            },
        })
        .unwrap();
        assert_eq!(written["clean"], false);
        assert_eq!(written["succeeded"], true);
        assert_eq!(written["written"], true);

        let write_skipped = serde_json::to_value(FormatAnswer {
            markdown_count: 1,
            outcome: FormatOutcome::WriteSkipped {
                changed_paths: vec![],
                skipped: NonEmpty::from_vec(vec![Skipped {
                    path: "bad.md".into(),
                    reason: "not UTF-8".into(),
                }])
                .unwrap(),
            },
        })
        .unwrap();
        assert_eq!(write_skipped["clean"], false);
        assert_eq!(write_skipped["succeeded"], false);
        assert_eq!(write_skipped["written"], true);
    }
}
