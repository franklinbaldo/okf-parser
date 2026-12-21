//! `init --infer-schema`: a starter `.schema.sql` for each type lacking one.
//!
//! Each scalar field gets the narrowest DuckDB type every observed value
//! casts into cleanly; a field that is always a list or mapping becomes
//! `JSON`; a field mixing both is left out for the author to decide.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use duckdb::Connection;
use duckdb::params_from_iter;
use duckdb::types::Value as DbValue;
use okf_engine::BundleData;
use okf_engine::specs::{Collision, Scaffold, SpecTemplate};
use okf_engine::write::create_exclusive;
use serde_json::Value;

use crate::catalog::{identifier_key, quote_ident};
use crate::declared::declared_schema_relative_path;

/// A starter column's type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum StarterKind {
    String,
    Boolean,
    Integer,
    Number,
    Date,
    Datetime,
    Json,
}

impl StarterKind {
    fn sql(self) -> &'static str {
        match self {
            Self::String => "VARCHAR",
            Self::Boolean => "BOOLEAN",
            Self::Integer => "BIGINT",
            Self::Number => "DOUBLE",
            Self::Date => "DATE",
            Self::Datetime => "TIMESTAMPTZ",
            Self::Json => "JSON",
        }
    }
}

/// How strictly a value must survive a candidate cast.
#[derive(Clone, Copy)]
enum Fit {
    /// Any successful cast.
    Cast,
    /// The cast prints back as the authored text: for the casts DuckDB makes
    /// lossy instead of refusing (`'10.50'` rounds to a `BIGINT`, a
    /// timestamp truncates to a `DATE`).
    RoundTrip,
    /// As `RoundTrip`, ignoring case: `True` is a boolean, `1` and `t` are not.
    RoundTripIgnoringCase,
}

/// Narrowest to widest; the first candidate every value fits wins.
const CANDIDATES: [(&str, StarterKind, Fit); 5] = [
    ("BOOLEAN", StarterKind::Boolean, Fit::RoundTripIgnoringCase),
    ("BIGINT", StarterKind::Integer, Fit::RoundTrip),
    ("DOUBLE", StarterKind::Number, Fit::Cast),
    ("DATE", StarterKind::Date, Fit::RoundTrip),
    ("TIMESTAMPTZ", StarterKind::Datetime, Fit::Cast),
];

struct ColumnProbe<'a> {
    name: &'a str,
    non_null_expr: String,
    candidate_exprs: [(StarterKind, String); CANDIDATES.len()],
}

impl<'a> ColumnProbe<'a> {
    fn new(name: &'a str, sql_name: &str) -> Self {
        let column = quote_ident(sql_name);
        let non_null_expr = format!("count({column})");
        let candidate_exprs = std::array::from_fn(|index| {
            let (sql, kind, fit) = CANDIDATES[index];
            let cast = format!("TRY_CAST({column} AS {sql})");
            let expr = match fit {
                Fit::Cast => format!("count({cast})"),
                Fit::RoundTrip => {
                    format!("count(*) FILTER (WHERE CAST({cast} AS VARCHAR) = {column})")
                }
                Fit::RoundTripIgnoringCase => {
                    format!("count(*) FILTER (WHERE CAST({cast} AS VARCHAR) = lower({column}))")
                }
            };
            (kind, expr)
        });
        Self {
            name,
            non_null_expr,
            candidate_exprs,
        }
    }

    fn exprs(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.non_null_expr.as_str())
            .chain(self.candidate_exprs.iter().map(|(_, expr)| expr.as_str()))
    }

    fn read_from_row(
        &self,
        row: &duckdb::Row<'_>,
        offset: usize,
    ) -> Result<(usize, Option<StarterKind>), duckdb::Error> {
        let next = offset + 1 + self.candidate_exprs.len();
        let non_null: i64 = row.get(offset)?;
        if non_null == 0 {
            return Ok((next, None));
        }
        let mut chosen = StarterKind::String;
        for (idx, (kind, _)) in self.candidate_exprs.iter().enumerate() {
            let matched: i64 = row.get(offset + 1 + idx)?;
            if matched == non_null {
                chosen = *kind;
                break;
            }
        }
        Ok((next, Some(chosen)))
    }
}

/// The kind of every column with at least one non-null value, in one
/// DuckDB pass over all columns at once.
pub fn infer_kinds(
    columns: &BTreeMap<String, Vec<Option<String>>>,
) -> Result<BTreeMap<String, StarterKind>, duckdb::Error> {
    if columns.is_empty() {
        return Ok(BTreeMap::new());
    }
    let connection = Connection::open_in_memory()?;
    connection.execute_batch("SET TimeZone = 'UTC'")?;
    let synthetic: Vec<(&str, String)> = columns
        .keys()
        .enumerate()
        .map(|(index, name)| (name.as_str(), format!("c{index}")))
        .collect();
    let definition: Vec<String> = synthetic
        .iter()
        .map(|(_, sql_name)| format!("{} VARCHAR", quote_ident(sql_name)))
        .collect();
    connection.execute_batch(&format!("CREATE TABLE t ({})", definition.join(", ")))?;
    let rows = columns.values().map(Vec::len).max().unwrap_or(0);
    if rows > 0 {
        let placeholders = vec!["?"; columns.len()].join(", ");
        let mut insert = connection.prepare(&format!("INSERT INTO t VALUES ({placeholders})"))?;
        for index in 0..rows {
            insert.execute(params_from_iter(columns.values().map(|values| {
                values
                    .get(index)
                    .cloned()
                    .flatten()
                    .map_or(DbValue::Null, DbValue::Text)
            })))?;
        }
    }
    let probes: Vec<ColumnProbe<'_>> = synthetic
        .iter()
        .map(|(name, sql_name)| ColumnProbe::new(name, sql_name))
        .collect();
    let select: Vec<&str> = probes.iter().flat_map(ColumnProbe::exprs).collect();
    connection.query_row(&format!("SELECT {} FROM t", select.join(", ")), [], |row| {
        let mut kinds = BTreeMap::new();
        let mut offset = 0;
        for probe in &probes {
            let (next, kind) = probe.read_from_row(row, offset)?;
            offset = next;
            if let Some(kind) = kind {
                kinds.insert(probe.name.to_owned(), kind);
            }
        }
        Ok(kinds)
    })
}

/// A starter `CREATE TABLE`, columns in name order.
pub fn render_starter_schema(
    concept_type: &str,
    columns: &BTreeMap<String, StarterKind>,
) -> String {
    let lines: Vec<String> = columns
        .iter()
        .map(|(name, kind)| format!("    {} {}", quote_ident(name), kind.sql()))
        .collect();
    format!(
        "CREATE TABLE {} (\n{}\n);\n",
        quote_ident(concept_type),
        lines.join(",\n")
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FieldShape {
    NullOnly,
    Scalar,
    Structured,
    Mixed,
}

impl FieldShape {
    fn observe(&mut self, value: &Value) {
        *self = match (*self, value) {
            (state, Value::Null) => state,
            (Self::NullOnly | Self::Structured, Value::Array(_) | Value::Object(_)) => {
                Self::Structured
            }
            (Self::Scalar, Value::Array(_) | Value::Object(_)) => Self::Mixed,
            (Self::NullOnly | Self::Scalar, _) => Self::Scalar,
            (Self::Structured | Self::Mixed, _) => Self::Mixed,
        };
    }
}

enum InferredFieldState<'a> {
    Single {
        canonical: &'a str,
        shape: FieldShape,
    },
    CaseConflict,
}

/// The starter columns of one type, from its documents' frontmatter.
pub fn starter_columns(
    documents: &[serde_json::Map<String, Value>],
) -> Result<BTreeMap<String, StarterKind>, duckdb::Error> {
    let mut fields: BTreeMap<String, InferredFieldState<'_>> = BTreeMap::new();
    for document in documents {
        for (key, value) in document {
            if key == "type" {
                continue;
            }
            let folded = identifier_key(key);
            match fields.get_mut(&folded) {
                None => {
                    let mut shape = FieldShape::NullOnly;
                    shape.observe(value);
                    fields.insert(
                        folded,
                        InferredFieldState::Single {
                            canonical: key.as_str(),
                            shape,
                        },
                    );
                }
                Some(InferredFieldState::Single { canonical, shape }) => {
                    if *canonical != key.as_str() {
                        fields.insert(folded, InferredFieldState::CaseConflict);
                    } else {
                        shape.observe(value);
                    }
                }
                Some(InferredFieldState::CaseConflict) => {}
            }
        }
    }
    let mut scalar_columns: BTreeMap<String, Vec<Option<String>>> = BTreeMap::new();
    let mut structured_names: Vec<&str> = Vec::new();
    for state in fields.into_values() {
        let InferredFieldState::Single { canonical, shape } = state else {
            continue;
        };
        match shape {
            FieldShape::Scalar => {
                let values = documents
                    .iter()
                    .map(|document| match document.get(canonical) {
                        None | Some(Value::Null) => None,
                        Some(Value::String(text)) => Some(text.clone()),
                        Some(other) => Some(other.to_string()),
                    })
                    .collect();
                scalar_columns.insert(canonical.to_owned(), values);
            }
            FieldShape::Structured => structured_names.push(canonical),
            FieldShape::NullOnly | FieldShape::Mixed => {}
        }
    }
    let mut kinds = infer_kinds(&scalar_columns)?;
    for name in structured_names {
        kinds.insert(name.to_owned(), StarterKind::Json);
    }
    Ok(kinds)
}

/// Why starter schemas could not be proposed or written.
#[derive(Debug)]
pub enum InferError {
    Db(duckdb::Error),
    Io(std::io::Error),
}

impl std::fmt::Display for InferError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Db(error) => write!(f, "DuckDB: {error}"),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for InferError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Db(error) => Some(error),
            Self::Io(error) => Some(error),
        }
    }
}

/// What scaffolding starter `.schema.sql` files would do: the schemas to
/// create, or the path collisions that block any write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StarterSchemaPlan {
    Blocked(Vec<Collision>),
    /// `(bundle-relative path, rendered SQL)` for each missing `.schema.sql`.
    Ready(Vec<(String, String)>),
}

struct CreatedTreeGuard {
    files: Vec<PathBuf>,
    dirs: Vec<PathBuf>,
}

impl CreatedTreeGuard {
    fn new() -> Self {
        Self {
            files: Vec::new(),
            dirs: Vec::new(),
        }
    }

    fn ensure_parent(&mut self, root: &Path, parent: &Path) -> std::io::Result<()> {
        let mut missing = Vec::new();
        let mut current = Some(parent);
        while let Some(dir) = current {
            if dir.exists() {
                break;
            }
            missing.push(dir.to_path_buf());
            if dir == root {
                break;
            }
            current = dir.parent();
        }
        for dir in missing.into_iter().rev() {
            match std::fs::create_dir(&dir) {
                Ok(()) => self.dirs.push(dir),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && dir.is_dir() => {
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn push_file(&mut self, path: PathBuf) {
        self.files.push(path);
    }

    fn disarm(mut self) {
        self.files.clear();
        self.dirs.clear();
    }
}

impl Drop for CreatedTreeGuard {
    fn drop(&mut self) {
        for path in self.files.drain(..).rev() {
            let _ = std::fs::remove_file(path);
        }
        for dir in self.dirs.drain(..).rev() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// Plan a starter `.schema.sql` for every type whose declaration is missing and
/// that has at least one inferable field.
pub fn plan_starter_schemas(
    data: &BundleData,
    template: SpecTemplate<'_>,
) -> Result<StarterSchemaPlan, InferError> {
    let root = Path::new(&data.root);
    let mut documents: BTreeMap<&str, Vec<serde_json::Map<String, Value>>> = BTreeMap::new();
    for concept in &data.concepts {
        if let Ok(Value::Object(frontmatter)) = serde_json::from_str(&concept.frontmatter_json) {
            documents
                .entry(concept.concept_type.as_str())
                .or_default()
                .push(frontmatter);
        }
    }
    let mut by_path: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for concept_type in documents.keys() {
        if let Some(relative) = declared_schema_relative_path(template, concept_type) {
            by_path.entry(relative).or_default().push(concept_type);
        }
    }
    let collisions: Vec<Collision> = by_path
        .iter()
        .filter(|(_, types)| types.len() > 1)
        .map(|(path, types)| Collision {
            path: path.clone(),
            types: types.iter().map(|name| (*name).to_owned()).collect(),
        })
        .collect();
    if !collisions.is_empty() {
        return Ok(StarterSchemaPlan::Blocked(collisions));
    }
    let mut planned = Vec::new();
    for (relative, types) in by_path {
        let path = root.join(&relative);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_file() => continue,
            Ok(_) => {
                return Err(InferError::Io(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    format!("starter schema path exists and is not a regular file: {relative}"),
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(InferError::Io(error)),
        }
        let concept_type = types[0];
        let columns = starter_columns(&documents[concept_type]).map_err(InferError::Db)?;
        if !columns.is_empty() {
            planned.push((relative, render_starter_schema(concept_type, &columns)));
        }
    }
    Ok(StarterSchemaPlan::Ready(planned))
}

/// Carry out a planned starter-schema scaffold, rolling back newly created
/// files and directories if a mid-loop I/O error occurs.
pub fn commit_starter_schemas(
    root: &Path,
    plan: StarterSchemaPlan,
    write: bool,
) -> Result<Scaffold, InferError> {
    let planned = match plan {
        StarterSchemaPlan::Blocked(collisions) => {
            return Ok(Scaffold {
                created: Vec::new(),
                would_create: Vec::new(),
                collisions,
                written: false,
            });
        }
        StarterSchemaPlan::Ready(planned) => planned,
    };
    if !write {
        return Ok(Scaffold {
            created: Vec::new(),
            would_create: planned.into_iter().map(|(relative, _)| relative).collect(),
            collisions: Vec::new(),
            written: false,
        });
    }
    let mut created = Vec::with_capacity(planned.len());
    let mut guard = CreatedTreeGuard::new();
    for (relative, content) in planned {
        let destination = root.join(&relative);
        if let Some(parent) = destination.parent() {
            guard.ensure_parent(root, parent).map_err(InferError::Io)?;
        }
        if create_exclusive(&destination, content.as_bytes()).map_err(InferError::Io)? {
            guard.push_file(destination);
            created.push(relative);
        }
    }
    guard.disarm();
    Ok(Scaffold {
        created,
        would_create: Vec::new(),
        collisions: Vec::new(),
        written: true,
    })
}

/// Propose, or with `write` create, a starter `.schema.sql` for every type
/// whose declaration is missing and that has at least one inferable field.
/// A derived-path collision blocks the whole call; existing files are never
/// touched.
pub fn scaffold_starter_schemas(
    data: &BundleData,
    template: SpecTemplate<'_>,
    write: bool,
) -> Result<Scaffold, InferError> {
    let plan = plan_starter_schemas(data, template)?;
    commit_starter_schemas(Path::new(&data.root), plan, write)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn column(values: &[Option<&str>]) -> Vec<Option<String>> {
        values
            .iter()
            .map(|value| value.map(str::to_owned))
            .collect()
    }

    #[test]
    fn the_narrowest_clean_cast_wins() {
        let columns = BTreeMap::from([
            ("flag".to_owned(), column(&[Some("true"), Some("False")])),
            ("bit".to_owned(), column(&[Some("1"), Some("0")])),
            ("n".to_owned(), column(&[Some("1"), None, Some("42")])),
            ("price".to_owned(), column(&[Some("10.50"), Some("3")])),
            ("day".to_owned(), column(&[Some("2026-01-15")])),
            (
                "at".to_owned(),
                column(&[Some("2026-01-15"), Some("2026-01-15T09:30:00Z")]),
            ),
            ("name".to_owned(), column(&[Some("Ada"), Some("7")])),
            ("empty".to_owned(), column(&[None, None])),
        ]);
        let kinds = infer_kinds(&columns).unwrap();
        assert_eq!(kinds["flag"], StarterKind::Boolean);
        assert_eq!(kinds["bit"], StarterKind::Integer);
        assert_eq!(kinds["n"], StarterKind::Integer);
        assert_eq!(kinds["price"], StarterKind::Number);
        assert_eq!(kinds["day"], StarterKind::Date);
        assert_eq!(kinds["at"], StarterKind::Datetime);
        assert_eq!(kinds["name"], StarterKind::String);
        assert!(!kinds.contains_key("empty"));
    }

    #[test]
    fn structured_fields_become_json_unless_mixed() {
        let documents: Vec<serde_json::Map<String, Value>> = [
            serde_json::json!({"type": "Note", "tags": ["a"], "mixed": "x", "n": "1"}),
            serde_json::json!({"type": "Note", "tags": [], "mixed": {"k": "v"}}),
        ]
        .into_iter()
        .map(|value| value.as_object().unwrap().clone())
        .collect();
        let columns = starter_columns(&documents).unwrap();
        assert_eq!(
            columns,
            BTreeMap::from([
                ("n".to_owned(), StarterKind::Integer),
                ("tags".to_owned(), StarterKind::Json),
            ])
        );
        assert_eq!(
            render_starter_schema("Note", &columns),
            "CREATE TABLE \"Note\" (\n    \"n\" BIGINT,\n    \"tags\" JSON\n);\n"
        );
    }

    #[test]
    fn commit_starter_schemas_rolls_back_on_mid_loop_io_error() {
        let root = std::env::temp_dir().join(format!("okf-infer-rollback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let plan = StarterSchemaPlan::Ready(vec![
            (
                "specs/first.schema.sql".into(),
                "CREATE TABLE \"First\" (a VARCHAR);\n".into(),
            ),
            (
                "specs/first.schema.sql/sub/second.schema.sql".into(),
                "CREATE TABLE \"Second\" (b VARCHAR);\n".into(),
            ),
        ]);
        let error = commit_starter_schemas(&root, plan, true).unwrap_err();
        assert!(
            !root.join("specs/first.schema.sql").exists(),
            "rollback failed after: {error}"
        );
        assert!(
            !root.join("specs").exists(),
            "created parent directory was not rolled back after: {error}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn case_colliding_fields_are_omitted_and_non_file_destination_is_rejected() {
        let documents: Vec<serde_json::Map<String, Value>> = [serde_json::json!({
            "type": "Note",
            "status": "draft",
            "Status": "final",
            "count": "3"
        })]
        .into_iter()
        .map(|value| value.as_object().unwrap().clone())
        .collect();
        let columns = starter_columns(&documents).unwrap();
        assert_eq!(
            columns,
            BTreeMap::from([("count".to_owned(), StarterKind::Integer)])
        );

        let root = std::env::temp_dir().join(format!("okf-infer-nonfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("specs/note.schema.sql")).unwrap();
        let data = BundleData {
            root: root.display().to_string(),
            concepts: vec![okf_engine::ConceptRecord {
                concept_id: "a".to_owned(),
                logical_key: "a.md".to_owned(),
                path: "a.md".to_owned(),
                concept_type: "Note".to_owned(),
                title: None,
                description: None,
                source_digest: String::new(),
                parsed_digest: String::new(),
                frontmatter_json: serde_json::json!({"type": "Note", "count": "1"}).to_string(),
                body: String::new(),
            }],
            reserved: Vec::new(),
            links: Vec::new(),
            diagnostics: Vec::new(),
            markdown_count: 1,
        };
        let err =
            plan_starter_schemas(&data, SpecTemplate::new("specs/{slug}.md").unwrap()).unwrap_err();
        assert!(matches!(err, InferError::Io(_)), "{err:?}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
