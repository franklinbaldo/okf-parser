mod commands;
mod engine;
mod mcp;
mod protocol;
mod python;
use clap::{Parser, Subcommand};
use serde::Deserialize;
use std::io::{self, Read, Write};
use std::path::PathBuf;

use commands::SchemaFormat;
use mcp::Transport;
use okf_db::export::ExportOptions;
use okf_db::import::{ExistingPolicy, ImportMode, ImportReport, TypedImportRequest};
use okf_db::query::QueryOptions;
use okf_db::schema::{RefsMode, ZodImport};
use okf_engine::search::{Detail, Mode, SearchOutput, SearchRequest};
/// The command line is declared here in full; every public command runs
/// natively in this binary (RFC 0024).
#[derive(Clone, Copy, clap::ValueEnum)]
enum ZodImportArg {
    Zod,
    Astro,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum RefsArg {
    Key,
    Embed,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum OnConflict {
    Skip,
    VerifyIdentical,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum SearchMode {
    Lexical,
    Literal,
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum SearchDetail {
    Compact,
    Score,
    Full,
}

#[derive(Parser)]
#[command(
    name = "okf-parser",
    version = env!("CARGO_PKG_VERSION"),
    about = "Validate, inspect and transform Open Knowledge Format bundles",
    arg_required_else_help = true
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    #[command(name = "__engine-facts", hide = true)]
    Facts,
    /// Preview or commit a single-concept body edit (JSON request on stdin).
    #[command(name = "__edit", hide = true)]
    Edit,
    /// Check a bundle for the Python shell (JSON request on stdin).
    #[command(name = "__check", hide = true)]
    CheckRequest,
    /// Scaffold specifications and starter schemas (JSON request on stdin).
    #[command(name = "__init", hide = true)]
    InitRequest,
    /// Export a bundle into DuckDB for the Python API (JSON request on stdin).
    #[command(name = "__export-duckdb", hide = true)]
    ExportRequest,
    /// Run a `.schema.sql` and read its declared table (JSON request on stdin).
    #[command(name = "__declared-schema", hide = true)]
    DeclaredSchema,
    /// Run a relational schema and read its keys (JSON request on stdin).
    #[command(name = "__relational-schema", hide = true)]
    RelationalSchema,
    /// Count concepts by type and optionally expose digests (JSON request on stdin).
    #[command(name = "__inventory", hide = true)]
    InventoryRequest,
    /// Summarize the resolved concept graph (JSON request on stdin).
    #[command(name = "__graph", hide = true)]
    GraphRequest,
    /// Format Markdown strings without reading or writing files (JSON request on stdin).
    #[command(name = "__format-text", hide = true)]
    FormatTextRequest,
    /// Plan and preview or commit an apply (JSON request on stdin).
    #[command(name = "__apply", hide = true)]
    ApplyRequest,
    /// Compile or render schema contracts for the Python API (JSON request on stdin).
    #[command(name = "__schema", hide = true)]
    SchemaRequest,
    /// Import a tabular source for the Python API (JSON request on stdin).
    #[command(name = "__import", hide = true)]
    ImportRequest,
    /// Check or rewrite the canonical form for the Python API (JSON request on stdin).
    #[command(name = "__format", hide = true)]
    FormatRequest,
    /// Search a loaded bundle for the Python shell (JSON request on stdin).
    #[command(name = "__search", hide = true)]
    SearchRequest,
    /// Query a loaded bundle for the Python shell (JSON request on stdin).
    #[command(name = "__sql", hide = true)]
    SqlRequest,
    /// Render new OKF documents canonically (JSON request on stdin).
    #[command(name = "__render", hide = true)]
    Render,
    /// List a bundle's Markdown files for the Python API (JSON request on stdin).
    #[command(name = "__discover", hide = true)]
    DiscoverRequest,
    /// Parse documents strictly for the Python API (JSON request on stdin).
    #[command(name = "__parse", hide = true)]
    ParseRequest,
    /// Parse or format a commit message for the Python API (JSON request on stdin).
    #[command(name = "__git-commit", hide = true)]
    GitCommitRequest,
    #[command(name = "__engine-load", hide = true)]
    Load {
        root: PathBuf,
        #[arg(long = "exclude")]
        exclude: Vec<String>,
        #[arg(long, default_value_t = 32)]
        read_concurrency: usize,
    },
    /// Validate every Markdown file recursively as OKF v0.2.
    Check {
        path: PathBuf,
        /// Skip files matching this gitignore-style pattern (repeatable).
        #[arg(long, value_name = "PATTERN")]
        exclude: Vec<String>,
        /// Require every type in use to have the document this template derives.
        #[arg(long, value_name = "TEMPLATE")]
        require_spec: Option<String>,
        /// Report the specification rules as errors instead of warnings.
        #[arg(long, requires = "require_spec")]
        normative_spec: bool,
        /// Check the keys and references declared in this SQL file (usually
        /// `okf.schema.sql`, relative to the bundle): OKF020-OKF022.
        #[arg(long, value_name = "PATH")]
        relational_schema: Option<PathBuf>,
        /// Explain how each candidate Markdown file participated.
        #[arg(long)]
        classify: bool,
    },
    /// Count concepts by type and optionally expose deterministic content digests.
    Inventory {
        path: PathBuf,
        #[arg(long)]
        exclude: Vec<String>,
        #[arg(long)]
        digests: bool,
    },
    /// Summarize the resolved concept graph.
    Graph {
        path: PathBuf,
        #[arg(long)]
        exclude: Vec<String>,
    },
    /// Scaffold missing specification documents, and optionally a starter `.schema.sql`.
    Init {
        path: PathBuf,
        /// Where each type's specification lives, e.g. `specs/{slug}.md`.
        #[arg(long, value_name = "TEMPLATE")]
        spec_template: String,
        /// Skip files matching this gitignore-style pattern (repeatable).
        #[arg(long, value_name = "PATTERN")]
        exclude: Vec<String>,
        /// Create the files; without it, only report what would be created.
        #[arg(long)]
        write: bool,
        /// Also propose a starter `.schema.sql` beside each spec that lacks
        /// one, typed from the values the documents use.
        #[arg(long)]
        infer_schema: bool,
    },
    /// Run one read-only SQL query over the bundle's tables.
    #[command(
        after_help = "Tables: concepts, links, reserved and diagnostics (schema okf) and, \
        with --spec-template, one per declared type (schema okf_types), all on the search path. \
        The query cannot read files, reach the network or change settings.\n\n\
        Example: okf-parser sql notes \"SELECT concept_type, count(*) FROM concepts GROUP BY 1\""
    )]
    Sql {
        path: PathBuf,
        /// One SQL query (SELECT, WITH, FROM ..., VALUES).
        query: String,
        /// Skip files matching this gitignore-style pattern (repeatable).
        #[arg(long, value_name = "PATTERN")]
        exclude: Vec<String>,
        /// Also materialize each declared type (see `duckdb --spec-template`).
        #[arg(long, value_name = "TEMPLATE")]
        spec_template: Option<String>,
        /// Return at most this many rows.
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Search concept bodies: body lines ranked by BM25, or matched literally.
    #[command(after_help = "Each non-blank body line is a passage. Rows are \
        `location<TAB>snippet`, where a location is `path#B<line>` (or `#B<start>-B<end>` \
        with --context); --detail full answers JSON with each hit's concept and digest.\n\n\
        Example: okf-parser search notes \"retry budget\" --type Runbook --context 1")]
    Search {
        path: PathBuf,
        query: String,
        /// `lexical` ranks by BM25 over case-folded words; `literal` matches the text.
        #[arg(long, value_enum, default_value_t = SearchMode::Lexical)]
        mode: SearchMode,
        /// Answer at most this many passages.
        #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u32).range(1..))]
        limit: u32,
        /// Widen each hit by this many body lines on each side.
        #[arg(long, default_value_t = 0)]
        context: u32,
        /// Only concepts of this type.
        #[arg(long = "type", value_name = "TYPE")]
        concept_type: Option<String>,
        /// Only documents matching this gitignore-style pattern (e.g. `legal/**`).
        #[arg(long = "path", value_name = "PATTERN")]
        path_glob: Option<String>,
        /// `compact` rows, rows with a `score` column, or `full` JSON.
        #[arg(long, value_enum, default_value_t = SearchDetail::Compact)]
        detail: SearchDetail,
        /// Skip files matching this gitignore-style pattern (repeatable).
        #[arg(long, value_name = "PATTERN")]
        exclude: Vec<String>,
    },
    /// Materialize every row of a DuckDB-readable source (CSV, Parquet, JSON) as a concept.
    #[command(
        after_help = "Each row becomes <type slug>/<id slug>.md with `type` and every \
        non-null column as text. Without --write the command only previews, and prints a \
        preview_token: pass it to --expected-preview-token to write only if neither the source \
        nor the destinations changed.\n\n\
        Exits 1 when two rows derive the same id or an existing document conflicts."
    )]
    Import {
        /// A file (CSV, Parquet, JSON, NDJSON) or anything DuckDB's FROM accepts.
        source: String,
        /// The bundle to create the documents in.
        path: PathBuf,
        /// The concept type of every row.
        #[arg(long = "type", value_name = "TYPE")]
        concept_type: String,
        /// The column naming each document; rows are numbered without it.
        #[arg(long)]
        id_column: Option<String>,
        /// Create the documents; without it, only preview.
        #[arg(long)]
        write: bool,
        /// Replace documents that already exist.
        #[arg(long, conflicts_with = "on_conflict")]
        overwrite: bool,
        /// What an existing document means: skip it, or verify it is the same.
        #[arg(long, value_enum, default_value_t = OnConflict::Skip)]
        on_conflict: OnConflict,
        /// Write only if this preview is still current.
        #[arg(long, value_name = "TOKEN", requires = "write")]
        expected_preview_token: Option<String>,
    },
    /// Export JSON Schema, Zod, Pydantic source, or GraphQL SDL.
    #[command(
        after_help = "One contract per concept type, compiled from every document's \
        frontmatter: a field is required when every document has it, nullable when one sets it \
        to null. --infer-types reads booleans, numbers and dates from the values; --cast fixes \
        one field's type; --spec-template adds each type's declared .schema.sql types; \
        --relational-schema turns declared foreign keys into references (--refs embed to \
        inline the referenced schema)."
    )]
    Schema {
        path: PathBuf,
        #[arg(long, value_enum, default_value_t = SchemaFormat::Json)]
        format: SchemaFormat,
        /// Infer booleans, integers, numbers, dates and datetimes from the values.
        #[arg(long)]
        infer_types: bool,
        /// Fix one field's type, as FIELD=TYPE (repeatable).
        #[arg(long, value_name = "FIELD=TYPE")]
        cast: Vec<String>,
        /// Skip files matching this gitignore-style pattern (repeatable).
        #[arg(long, value_name = "PATTERN")]
        exclude: Vec<String>,
        /// Where the Zod output imports `z` from (default: zod).
        #[arg(long, value_enum)]
        zod_import: Option<ZodImportArg>,
        /// Read each type's declared `.schema.sql` beside its specification.
        #[arg(long, value_name = "TEMPLATE")]
        spec_template: Option<String>,
        /// Export declared foreign keys (okf.schema.sql) as references.
        #[arg(long, value_name = "PATH")]
        relational_schema: Option<String>,
        /// A reference's shape: the key's value, or the embedded schema (default: key).
        #[arg(long, value_enum)]
        refs: Option<RefsArg>,
    },
    /// Check the canonical Markdown form, rewriting only with --write.
    #[command(
        after_help = "Only syntax is normalized: list markers and numbering, `*` \
        emphasis, ATX headings, compact tables, hard breaks, blank lines, trailing whitespace, \
        the final newline and simple frontmatter order. Text, code and HTML are kept byte for \
        byte, and a document the rewrite would change the meaning of is skipped, not written.\n\n\
        Exits 1 while any document is not canonical (without --write) or was skipped."
    )]
    Format {
        path: PathBuf,
        /// Rewrite the files; all of them or, on a write error, none.
        #[arg(long)]
        write: bool,
        /// Skip files matching this gitignore-style pattern (repeatable).
        #[arg(long, value_name = "PATTERN")]
        exclude: Vec<String>,
    },
    /// Edit frontmatter fields with SQL: each type is a table, each field a column.
    #[command(
        group(
            clap::ArgGroup::new("mutation")
                .required(true)
                .args(["sql", "type_name"])
        ),
        after_help = "The script runs over one table per concept type (named for the \
        type, one VARCHAR column per scalar field) and any statements go: UPDATE, ALTER TABLE \
        ... ADD/DROP/RENAME COLUMN, UPDATE ... FROM across types. The final tables are the \
        answer: a changed value sets the field, NULL removes it, a dropped column removes it \
        everywhere. Rows and __okf_* columns cannot change.\n\n\
        Example: okf-parser apply notes --sql \"UPDATE Note SET status = 'final' WHERE status = 'draft'\""
    )]
    Apply {
        path: PathBuf,
        /// The SQL script.
        #[arg(long, conflicts_with_all = ["type_name", "field", "from", "to"])]
        sql: Option<String>,
        /// Shorthand: the type whose field changes (with --field, --from, --to).
        #[arg(long = "type", requires_all = ["field", "from", "to"])]
        type_name: Option<String>,
        /// Shorthand: the field to change.
        #[arg(long, requires = "type_name")]
        field: Option<String>,
        /// Shorthand: change the field where it has this value...
        #[arg(long, requires = "type_name")]
        from: Option<String>,
        /// ...to this one.
        #[arg(long, requires = "type_name")]
        to: Option<String>,
        /// Write the changes; without it, only report what would change.
        #[arg(long)]
        write: bool,
        /// Skip files matching this gitignore-style pattern (repeatable).
        #[arg(long, value_name = "PATTERN")]
        exclude: Vec<String>,
        /// Materialize declared types as typed, read-only columns for filtering.
        #[arg(long, value_name = "TEMPLATE")]
        spec_template: Option<String>,
        /// Refuse to write unless the changes match this reviewed preview.
        #[arg(long, value_name = "TOKEN", requires = "write")]
        expected_preview_token: Option<String>,
    },
    /// Materialize an OKF bundle into a DuckDB database file.
    #[command(
        after_help = "Tables: concepts, links, reserved and diagnostics in SCHEMA; with \
        --spec-template, one table per declared type in SCHEMA_types."
    )]
    Duckdb {
        path: PathBuf,
        /// The DuckDB database to write: a file, or `:memory:`.
        #[arg(default_value = "knowledge.duckdb")]
        database: String,
        /// The schema that receives the tables.
        #[arg(default_value = "okf")]
        schema: String,
        /// Replace tables the schema already has instead of refusing.
        #[arg(long)]
        overwrite: bool,
        /// Skip files matching this gitignore-style pattern (repeatable).
        #[arg(long, value_name = "PATTERN")]
        exclude: Vec<String>,
        /// Run each type's `.schema.sql` beside the spec this template derives
        /// and write its typed table into `{schema}_types`.
        #[arg(long, value_name = "TEMPLATE")]
        spec_template: Option<String>,
    },
    /// Validate one commit message file, as a `commit-msg` hook does.
    ///
    /// Prints nothing and exits 0 for a valid message; otherwise prints
    /// `PATH[:LINE]: CODE: message` to stderr and exits 1. The message is
    /// never rewritten.
    #[command(name = "commit-msg")]
    CommitMsg {
        /// The message file Git passes to the hook.
        path: PathBuf,
        /// Reject a plain message that has no `--- okf` envelope.
        #[arg(long)]
        require_envelope: bool,
    },
    /// List the opt-in OKF type packs embedded in okf-parser.
    Packs,
    /// Preview or install a type pack's specification files into a bundle.
    ///
    /// Exits 1 when a pack file would replace different existing content;
    /// nothing is written then.
    #[command(name = "add-pack")]
    AddPack {
        /// An embedded pack's name, or a directory holding a `pack.json`.
        pack: String,
        #[arg(default_value = ".")]
        path: PathBuf,
        /// Copy the planned files; without it, only preview.
        #[arg(long)]
        write: bool,
    },
    /// Serve effect-aware MCP tools, exposing explicit commit tools only on opt-in.
    Serve {
        #[arg(long, value_enum, default_value_t = Transport::Stdio)]
        transport: Transport,
        /// HTTP bind address (HTTP transport only; default: 127.0.0.1).
        #[arg(long)]
        host: Option<String>,
        /// HTTP bind port (HTTP transport only; default: 8000).
        #[arg(long)]
        port: Option<u16>,
        /// Accept this HTTP `Host` header (repeatable), e.g. the public hostname
        /// behind a proxy. Loopback names are always accepted.
        #[arg(long = "allowed-host")]
        allowed_host: Vec<String>,
        /// Also register the tools that commit changes to the bundle.
        #[arg(long)]
        allow_write: bool,
    },
}
#[derive(Deserialize)]
struct Legacy {
    documents: Vec<String>,
}

type Outcome = Result<i32, Box<dyn std::error::Error>>;

fn stdin_text() -> io::Result<String> {
    let mut input = String::new();
    io::stdin().read_to_string(&mut input)?;
    Ok(input)
}

/// Print a report as the CLI's JSON and exit with `code`.
fn print(report: &impl serde::Serialize, code: i32) -> Outcome {
    io::stdout()
        .lock()
        .write_all(commands::render(report)?.as_bytes())?;
    Ok(code)
}

fn serve_transport_config(
    transport: Transport,
    host: Option<String>,
    port: Option<u16>,
    allowed_host: Vec<String>,
) -> Result<mcp::TransportConfig, &'static str> {
    match transport {
        Transport::Stdio => {
            if host.is_some() || port.is_some() || !allowed_host.is_empty() {
                return Err("--host, --port, and --allowed-host require --transport http");
            }
            Ok(mcp::TransportConfig::Stdio)
        }
        Transport::Http => {
            let host = match host {
                Some(raw) => mcp::BindHost::parse(&raw)?,
                None => mcp::BindHost::localhost_ipv4(),
            };
            if allowed_host.iter().any(|entry| entry.trim().is_empty()) {
                return Err("--allowed-host must not be empty");
            }
            Ok(mcp::TransportConfig::Http {
                host,
                port: port.unwrap_or(8000),
                allowed_hosts: allowed_host,
            })
        }
    }
}

fn run() -> Outcome {
    let cli = Cli::parse();
    match cli.command {
        Command::Facts => {
            let request: Legacy = serde_json::from_str(&stdin_text()?)?;
            let facts: Vec<_> = request
                .documents
                .iter()
                .map(|v| engine::markdown_facts(v))
                .collect();
            serde_json::to_writer(io::stdout().lock(), &facts)?;
        }
        Command::Edit => {
            serde_json::to_writer(io::stdout().lock(), &protocol::edit(&stdin_text()?)?)?;
        }
        Command::CheckRequest => {
            serde_json::to_writer(io::stdout().lock(), &protocol::check(&stdin_text()?)?)?;
        }
        Command::InitRequest => {
            serde_json::to_writer(io::stdout().lock(), &protocol::init(&stdin_text()?)?)?;
        }
        Command::ExportRequest => {
            let response = protocol::export_duckdb(&stdin_text()?)?;
            serde_json::to_writer(io::stdout().lock(), &response)?;
        }
        Command::DeclaredSchema => {
            let response = protocol::declared_schema(&stdin_text()?)?;
            serde_json::to_writer(io::stdout().lock(), &response)?;
        }
        Command::RelationalSchema => {
            let response = protocol::relational_schema(&stdin_text()?)?;
            serde_json::to_writer(io::stdout().lock(), &response)?;
        }
        Command::InventoryRequest => {
            serde_json::to_writer(io::stdout().lock(), &protocol::inventory(&stdin_text()?)?)?;
        }
        Command::GraphRequest => {
            serde_json::to_writer(io::stdout().lock(), &protocol::graph(&stdin_text()?)?)?;
        }
        Command::FormatTextRequest => {
            let response = protocol::format_text(&stdin_text()?)?;
            serde_json::to_writer(io::stdout().lock(), &response)?;
        }
        Command::ApplyRequest => {
            serde_json::to_writer(io::stdout().lock(), &protocol::apply(&stdin_text()?)?)?;
        }
        Command::SearchRequest => {
            serde_json::to_writer(io::stdout().lock(), &protocol::search(&stdin_text()?)?)?;
        }
        Command::SqlRequest => {
            serde_json::to_writer(io::stdout().lock(), &protocol::sql(&stdin_text()?)?)?;
        }
        Command::Render => {
            serde_json::to_writer(io::stdout().lock(), &protocol::render(&stdin_text()?)?)?;
        }
        Command::DiscoverRequest => {
            serde_json::to_writer(io::stdout().lock(), &protocol::discover(&stdin_text()?)?)?;
        }
        Command::ParseRequest => {
            serde_json::to_writer(io::stdout().lock(), &protocol::parse(&stdin_text()?)?)?;
        }
        Command::GitCommitRequest => {
            let response = protocol::git_commit(&stdin_text()?)?;
            serde_json::to_writer(io::stdout().lock(), &response)?;
        }
        Command::Load {
            root,
            exclude,
            read_concurrency,
        } => {
            let data = engine::load_bundle(&root, &exclude, read_concurrency)?;
            serde_json::to_writer(io::stdout().lock(), &protocol::LoadResponse::new(&data))?;
        }
        Command::Import {
            source,
            path,
            concept_type,
            id_column,
            write,
            overwrite,
            on_conflict,
            expected_preview_token,
        } => {
            let existing = if overwrite {
                ExistingPolicy::Overwrite
            } else {
                match on_conflict {
                    OnConflict::Skip => ExistingPolicy::Skip,
                    OnConflict::VerifyIdentical => ExistingPolicy::VerifyIdentical,
                }
            };
            let mode = if write {
                ImportMode::Commit {
                    expected_preview_token: expected_preview_token.as_deref(),
                }
            } else {
                ImportMode::Preview
            };
            let outcome = commands::import(&TypedImportRequest {
                source: &source,
                root: &path,
                concept_type: &concept_type,
                id_column: id_column.as_deref(),
                existing,
                mode,
            })?;
            let code = i32::from(commands::import_blocked(&outcome));
            let report = ImportReport::from(outcome);
            return print(&report, code);
        }
        Command::ImportRequest => {
            serde_json::to_writer(io::stdout().lock(), &protocol::import(&stdin_text()?)?)?;
        }
        Command::Schema {
            path,
            format,
            infer_types,
            cast,
            exclude,
            zod_import,
            spec_template,
            relational_schema,
            refs,
        } => {
            let zod_import = zod_import.map(|arg| match arg {
                ZodImportArg::Zod => ZodImport::Zod,
                ZodImportArg::Astro => ZodImport::Astro,
            });
            let refs = refs.map(|arg| match arg {
                RefsArg::Key => RefsMode::Key,
                RefsArg::Embed => RefsMode::Embed,
            });
            let target =
                commands::RenderTarget::from_parts(format, zod_import, relational_schema, refs)?;
            let plan = commands::RenderSchemaPlan {
                common: commands::SchemaCommonOptions {
                    exclude,
                    infer_types,
                    casts: cast,
                    spec_template,
                },
                target,
            };
            return match commands::render_schema(&path, &plan)? {
                commands::RenderedSchema::Json(payload) => print(&payload, 0),
                commands::RenderedSchema::Zod(text) | commands::RenderedSchema::Pydantic(text) => {
                    writeln!(io::stdout().lock(), "{}", text.trim_end_matches('\n'))?;
                    Ok(0)
                }
                commands::RenderedSchema::Graphql { sdl, .. } => {
                    writeln!(io::stdout().lock(), "{}", sdl.sdl.trim_end_matches('\n'))?;
                    Ok(0)
                }
            };
        }
        Command::SchemaRequest => {
            serde_json::to_writer(io::stdout().lock(), &protocol::schema(&stdin_text()?)?)?;
        }
        Command::CommitMsg {
            path,
            require_envelope,
        } => {
            let source = match std::fs::read_to_string(&path) {
                Ok(source) => source,
                Err(error) => {
                    eprintln!(
                        "okf-parser commit-msg: cannot read {}: {error}",
                        path.display()
                    );
                    return Ok(1);
                }
            };
            return Ok(
                match okf_engine::git_commit::validate(&source, require_envelope) {
                    Ok(_) => 0,
                    Err(error) => {
                        let location = match error.line {
                            Some(line) => format!("{}:{line}", path.display()),
                            None => path.display().to_string(),
                        };
                        eprintln!("{location}: {}: {error}", error.code);
                        1
                    }
                },
            );
        }
        Command::Packs => {
            let packs = okf_engine::packs::builtin()?;
            let summaries: Vec<_> = packs.iter().map(okf_engine::packs::Pack::summary).collect();
            return print(&serde_json::json!({ "packs": summaries }), 0);
        }
        Command::AddPack { pack, path, write } => {
            let pack = okf_engine::packs::resolve(&pack)?;
            let report = okf_engine::packs::install(&pack, &path, write)?;
            let code = i32::from(!report.collisions.is_empty());
            return print(&report, code);
        }
        Command::Check {
            path,
            exclude,
            require_spec,
            normative_spec,
            relational_schema,
            classify,
        } => {
            let options = commands::CheckOptions::from_parts(
                require_spec.as_deref(),
                normative_spec,
                classify,
                relational_schema.as_deref(),
            )?;
            let report = commands::check(&path, &exclude, options)?;
            let code = i32::from(!report.conformant);
            return print(&report, code);
        }
        Command::Inventory {
            path,
            exclude,
            digests,
        } => return print(&commands::inventory(&path, &exclude, digests)?, 0),
        Command::Graph { path, exclude } => return print(&commands::graph(&path, &exclude)?, 0),
        Command::Init {
            path,
            spec_template,
            exclude,
            write,
            infer_schema,
        } => {
            let report = commands::init(&path, &exclude, &spec_template, write, infer_schema)?;
            let code = i32::from(report.collided());
            return print(&report, code);
        }
        Command::Apply {
            path,
            sql,
            type_name,
            field,
            from,
            to,
            write,
            exclude,
            spec_template,
            expected_preview_token,
        } => {
            let spec = commands::ApplySpec::from_parts(sql, type_name, field, from, to)?;
            let mode = commands::WriteMode::from_parts(write, expected_preview_token)?;
            let result = commands::apply(commands::TypedApplyRequest {
                path,
                spec,
                exclude,
                spec_template,
                mode,
            })?;
            let code = i32::from(!result.succeeded());
            return print(&result, code);
        }
        Command::Format {
            path,
            write,
            exclude,
        } => {
            let answer = commands::format(&path, &exclude, write)?;
            let code = i32::from(!answer.succeeded());
            return print(&answer, code);
        }
        Command::FormatRequest => {
            serde_json::to_writer(io::stdout().lock(), &protocol::format(&stdin_text()?)?)?;
        }
        Command::Search {
            path,
            query,
            mode,
            limit,
            context,
            concept_type,
            path_glob,
            detail,
            exclude,
        } => {
            let request = SearchRequest {
                query: &query,
                mode: match mode {
                    SearchMode::Lexical => Mode::Lexical,
                    SearchMode::Literal => Mode::Literal,
                },
                limit: limit as usize,
                context: context as usize,
                concept_type: concept_type.as_deref(),
                path_glob: path_glob.as_deref(),
                detail: match detail {
                    SearchDetail::Compact => Detail::Compact,
                    SearchDetail::Score => Detail::Score,
                    SearchDetail::Full => Detail::Full,
                },
            };
            return match commands::search(&path, &exclude, &request)? {
                SearchOutput::Rows(rows) => {
                    writeln!(io::stdout().lock(), "{rows}")?;
                    Ok(0)
                }
                full @ SearchOutput::Full(_) => print(&full, 0),
            };
        }
        Command::Sql {
            path,
            query,
            exclude,
            spec_template,
            limit,
        } => {
            let options = QueryOptions {
                spec_template: spec_template.as_deref(),
                limit,
            };
            return print(&commands::sql(&path, &exclude, &query, options)?, 0);
        }
        Command::Duckdb {
            path,
            database,
            schema,
            overwrite,
            exclude,
            spec_template,
        } => {
            let options = ExportOptions {
                database: &database,
                schema: &schema,
                overwrite,
                exclude: &exclude,
                spec_template: spec_template.as_deref(),
            };
            let answer = commands::export(&path, &options)?;
            let code = i32::from(answer.refused());
            return print(&answer, code);
        }
        Command::Serve {
            transport,
            host,
            port,
            allowed_host,
            allow_write,
        } => {
            let config = serve_transport_config(transport, host, port, allowed_host)?;
            let profile = if allow_write {
                mcp::ServerProfile::AllowWrite
            } else {
                mcp::ServerProfile::ReadOnly
            };
            mcp::serve(config, profile)?;
        }
    }
    Ok(0)
}

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("okf-parser: {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn help_lists_every_public_command_and_hides_the_protocol() {
        let help = Cli::command().render_long_help().to_string();
        for command in [
            "check",
            "sql",
            "inventory",
            "graph",
            "init",
            "import",
            "schema",
            "format",
            "apply",
            "duckdb",
            "packs",
            "add-pack",
            "serve",
        ] {
            assert!(
                help.lines()
                    .any(|line| line.trim_start().starts_with(command)),
                "{command} missing from:\n{help}"
            );
        }
        assert!(!help.contains("__"), "{help}");
    }

    #[test]
    fn serve_rejects_http_flags_when_stdio_is_active() {
        let parsed = Cli::try_parse_from([
            "okf-parser",
            "serve",
            "--transport",
            "stdio",
            "--port",
            "9000",
        ])
        .unwrap();
        let Command::Serve {
            transport,
            host,
            port,
            allowed_host,
            ..
        } = parsed.command
        else {
            panic!("expected Serve");
        };
        assert!(serve_transport_config(transport, host, port, allowed_host).is_err());

        assert!(
            serve_transport_config(Transport::Stdio, Some("127.0.0.1".into()), None, vec![])
                .is_err()
        );
        assert!(
            serve_transport_config(Transport::Stdio, None, None, vec!["example.com".into()])
                .is_err()
        );
        assert_eq!(
            serve_transport_config(Transport::Stdio, None, None, vec![]).unwrap(),
            mcp::TransportConfig::Stdio
        );
        assert_eq!(
            serve_transport_config(Transport::Http, None, None, vec![]).unwrap(),
            mcp::TransportConfig::Http {
                host: mcp::BindHost::localhost_ipv4(),
                port: 8000,
                allowed_hosts: vec![],
            }
        );
        assert_eq!(
            serve_transport_config(Transport::Http, Some("[::]".into()), Some(9090), vec![])
                .unwrap(),
            mcp::TransportConfig::Http {
                host: mcp::BindHost::parse("::").unwrap(),
                port: 9090,
                allowed_hosts: vec![],
            }
        );
        assert!(
            serve_transport_config(Transport::Http, Some("host:8000".into()), None, vec![])
                .is_err()
        );
        assert!(serve_transport_config(Transport::Http, None, None, vec!["   ".into()]).is_err());
    }

    #[test]
    fn apply_cli_enforces_mutation_group_and_write_for_token() {
        assert!(Cli::try_parse_from(["okf-parser", "apply", "."]).is_err());
        assert!(
            Cli::try_parse_from([
                "okf-parser",
                "apply",
                ".",
                "--sql",
                "UPDATE Note SET a = '1'",
                "--type",
                "Note",
                "--field",
                "a",
                "--from",
                "0",
                "--to",
                "1"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "okf-parser",
                "apply",
                ".",
                "--sql",
                "UPDATE Note SET a = '1'",
                "--expected-preview-token",
                "tok"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "okf-parser",
                "apply",
                ".",
                "--sql",
                "UPDATE Note SET a = '1'",
                "--write",
                "--expected-preview-token",
                "tok"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "okf-parser",
                "apply",
                ".",
                "--type",
                "Note",
                "--field",
                "a",
                "--from",
                "0",
                "--to",
                "1"
            ])
            .is_ok()
        );
    }

    #[test]
    fn check_cli_requires_spec_for_normative_spec() {
        assert!(Cli::try_parse_from(["okf-parser", "check", ".", "--normative-spec"]).is_err());
        assert!(
            Cli::try_parse_from([
                "okf-parser",
                "check",
                ".",
                "--require-spec",
                "specs/{slug}.md",
                "--normative-spec"
            ])
            .is_ok()
        );
    }

    #[test]
    fn import_cli_enforces_overwrite_conflict_and_token_requires_write() {
        assert!(
            Cli::try_parse_from(["okf-parser", "import", "a.csv", ".", "--type", "Note"]).is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "okf-parser",
                "import",
                "a.csv",
                ".",
                "--type",
                "Note",
                "--overwrite"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "okf-parser",
                "import",
                "a.csv",
                ".",
                "--type",
                "Note",
                "--on-conflict",
                "verify-identical"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "okf-parser",
                "import",
                "a.csv",
                ".",
                "--type",
                "Note",
                "--overwrite",
                "--on-conflict",
                "verify-identical"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "okf-parser",
                "import",
                "a.csv",
                ".",
                "--type",
                "Note",
                "--overwrite",
                "--on-conflict",
                "skip"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "okf-parser",
                "import",
                "a.csv",
                ".",
                "--type",
                "Note",
                "--expected-preview-token",
                "tok"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "okf-parser",
                "import",
                "a.csv",
                ".",
                "--type",
                "Note",
                "--write",
                "--expected-preview-token",
                "tok"
            ])
            .is_ok()
        );
    }
}
