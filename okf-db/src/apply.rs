//! `okf-parser apply`: frontmatter edits written as SQL (RFC 0005).
//!
//! Each concept type becomes a table (named for the exact `type`), each
//! scalar frontmatter field a `VARCHAR` column and each flat scalar list a
//! list column, in a fresh in-memory database locked like `okf-parser sql`'s:
//! no files, no network, no settings. The
//! script then runs whole, any statements in any order (`ALTER TABLE`,
//! `UPDATE`, `UPDATE ... FROM` across types, helper tables), and **the final
//! tables are the answer**, row by row, column by column:
//!
//! - a column with a value different from the authored one sets the field;
//!   scalar values stay strings and flat lists stay structured lists;
//! - a column that became NULL where the field had a value removes it;
//! - a column that no longer exists (dropped, or renamed, which moves its
//!   values to the new name) removes the field from every document that had it.
//!
//! How the script got there is never inspected. What it may not do: add or
//! remove rows, change the compiler-owned `__okf_*` columns, or overwrite a
//! mapping, nested list, or field that mixes scalar and list values. Declared
//! scalar fields remain typed and read-only with a spec template; declared
//! list fields are typed and writable so DuckDB can enforce their list type,
//! `NOT NULL`, and applicable `CHECK` constraints.
//!
//! One consequence of reading the final state: `SET x = NULL` on a document
//! whose `x` is an explicit YAML `null` keeps it (NULL did not change);
//! dropping the column removes it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::Path;

use duckdb::Connection;
use duckdb::types::Value as DbValue;
use okf_engine::specs::{SpecTemplate, SpecTemplateError, split_lines};
use okf_engine::write::{ConceptChanges, PlannedConcept};
use serde_json::{Map, Value};

use crate::catalog::{LogicalType, RawCarrier, Schema, identifier_key, quote_ident, quote_literal};
use crate::declared::{DeclaredSchema, DeclaredSchemaError, discover_declared_schemas};
use crate::query::{LockedSandbox, MaterializingDb};
use crate::typed::{ConceptRow, TypedField, TypedTableError, TypedTablePlan, compile_plan};

const PROTECTED: [(&str, &str); 6] = [
    ("__okf_path", "VARCHAR"),
    ("__okf_concept_id", "VARCHAR"),
    ("__okf_logical_key", "VARCHAR"),
    ("__okf_body", "VARCHAR"),
    ("__okf_body_lines", "VARCHAR[]"),
    ("__okf_frontmatter", "VARCHAR"),
];
const OKF_PREFIX: &str = "__okf_";

/// Why an apply could not be planned. Nothing was written.
#[derive(Debug)]
pub enum PlanError {
    SpecTemplate(SpecTemplateError),
    Declared(DeclaredSchemaError),
    Typed {
        concept_type: String,
        error: TypedTableError,
    },
    /// An authored field uses the compiler's `__okf_` prefix.
    ReservedField {
        concept_type: String,
        field: String,
    },
    /// Two types, or two fields of one type, are one DuckDB identifier.
    Collision {
        concept_type: String,
        detail: String,
    },
    /// The script itself failed.
    Script(duckdb::Error),
    /// The script broke one of the rules the final state must satisfy.
    Contract(String),
    Db(duckdb::Error),
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SpecTemplate(error) => error.fmt(f),
            Self::Declared(error) => error.fmt(f),
            Self::Typed {
                concept_type,
                error,
            } => write!(
                f,
                "type `{concept_type}` cannot become a typed table: {error}"
            ),
            Self::ReservedField {
                concept_type,
                field,
            } => write!(
                f,
                "type `{concept_type}` has a field `{field}` in the reserved __okf_ namespace"
            ),
            Self::Collision {
                concept_type,
                detail,
            } => write!(
                f,
                "type `{concept_type}` collides with another type or field under DuckDB's \
                 case-insensitive identifiers: {detail}"
            ),
            Self::Script(error) => write!(f, "script failed: {error}"),
            Self::Contract(message) => f.write_str(message),
            Self::Db(error) => write!(f, "DuckDB: {error}"),
        }
    }
}

impl std::error::Error for PlanError {}

impl From<duckdb::Error> for PlanError {
    fn from(error: duckdb::Error) -> Self {
        Self::Db(error)
    }
}

/// `UPDATE "type" SET "field" = 'to' WHERE "field" = 'from'`, quoted.
pub fn sugar_sql(concept_type: &str, field: &str, from: &str, to: &str) -> String {
    let field = quote_ident(field);
    format!(
        "UPDATE {} SET {field} = {} WHERE {field} = {}",
        quote_ident(concept_type),
        quote_literal(to),
        quote_literal(from)
    )
}

/// Pass-1 structural shape observed for a single authored frontmatter field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObservedShape {
    NullOnly,
    Scalar,
    FlatList,
    Structured,
}

impl ObservedShape {
    fn observe(&mut self, value: &Value) {
        *self = match (*self, value) {
            (state, Value::Null) => state,
            (Self::NullOnly | Self::Scalar, Value::String(_)) => Self::Scalar,
            (Self::NullOnly | Self::FlatList, value) if flat_list(value) => Self::FlatList,
            _ => Self::Structured,
        };
    }
}

struct ObservedField {
    canonical: String,
    shape: ObservedShape,
    conflict: Option<String>,
}

/// Single authoritative classification for every column/field of a type table,
/// built once before materialization and immutable afterward.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColumnRole {
    CompilerProtected,
    DeclaredRawCarrier,
    DeclaredReadOnly,
    WritableScalar,
    WritableList { declared: bool },
    NonWritableStructured,
}

impl ColumnRole {
    const fn is_owned(self) -> bool {
        matches!(
            self,
            Self::CompilerProtected | Self::DeclaredRawCarrier | Self::DeclaredReadOnly
        )
    }

    const fn is_writable(self) -> bool {
        matches!(self, Self::WritableScalar | Self::WritableList { .. })
    }
}

struct ColumnEntry {
    canonical: String,
    role: ColumnRole,
}

/// One type's table: what was materialized and what the script may change.
struct TypeTable<'a> {
    name: &'a str,
    concepts: Vec<&'a PlannedConcept>,
    roles: BTreeMap<String, ColumnEntry>,
}

impl<'a> TypeTable<'a> {
    fn new_plain(
        name: &'a str,
        concepts: Vec<&'a PlannedConcept>,
        observed: BTreeMap<String, ObservedField>,
    ) -> Result<Self, PlanError> {
        let mut roles = Self::base_roles();
        for (key, field) in observed {
            if let Some(other) = field.conflict {
                return Err(PlanError::Collision {
                    concept_type: name.to_owned(),
                    detail: format!("field `{}` collides with `{other}`", field.canonical),
                });
            }
            let role = match field.shape {
                ObservedShape::NullOnly | ObservedShape::Scalar => ColumnRole::WritableScalar,
                ObservedShape::FlatList => ColumnRole::WritableList { declared: false },
                ObservedShape::Structured => ColumnRole::NonWritableStructured,
            };
            roles.insert(
                key,
                ColumnEntry {
                    canonical: field.canonical,
                    role,
                },
            );
        }
        Ok(Self {
            name,
            concepts,
            roles,
        })
    }

    fn new_declared(
        name: &'a str,
        concepts: Vec<&'a PlannedConcept>,
        observed: BTreeMap<String, ObservedField>,
        plan: &TypedTablePlan,
    ) -> Self {
        let mut roles = Self::base_roles();
        let mut declared_keys = HashSet::new();
        for field in &plan.fields {
            match field {
                TypedField::Declared {
                    name,
                    raw_name,
                    logical_type,
                    ..
                } => {
                    let key = identifier_key(name);
                    let observed_shape = observed.get(&key).map(|entry| entry.shape);
                    let writable_list = logical_type.raw_carrier() == RawCarrier::FlatListJson
                        && matches!(
                            observed_shape,
                            None | Some(ObservedShape::NullOnly | ObservedShape::FlatList)
                        );
                    declared_keys.insert(key.clone());
                    if writable_list {
                        roles.insert(
                            key,
                            ColumnEntry {
                                canonical: name.clone(),
                                role: ColumnRole::WritableList { declared: true },
                            },
                        );
                    } else {
                        roles.insert(
                            identifier_key(raw_name),
                            ColumnEntry {
                                canonical: raw_name.clone(),
                                role: ColumnRole::DeclaredRawCarrier,
                            },
                        );
                        roles.insert(
                            key,
                            ColumnEntry {
                                canonical: name.clone(),
                                role: ColumnRole::DeclaredReadOnly,
                            },
                        );
                    }
                }
                TypedField::Undeclared { name } => {
                    roles.insert(
                        identifier_key(name),
                        ColumnEntry {
                            canonical: name.clone(),
                            role: ColumnRole::WritableScalar,
                        },
                    );
                }
            }
        }
        // Any undeclared field omitted from `plan.fields` (including flat
        // lists on declared types!) must remain non-writable so an ALTER TABLE
        // ADD COLUMN cannot overwrite authored structured/list data.
        for (key, field) in observed {
            if declared_keys.contains(&key) {
                continue;
            }
            if matches!(
                field.shape,
                ObservedShape::FlatList | ObservedShape::Structured
            ) {
                roles.entry(key).or_insert(ColumnEntry {
                    canonical: field.canonical,
                    role: ColumnRole::NonWritableStructured,
                });
            }
        }
        Self {
            name,
            concepts,
            roles,
        }
    }

    fn base_roles() -> BTreeMap<String, ColumnEntry> {
        PROTECTED
            .iter()
            .map(|(name, _)| {
                (
                    identifier_key(name),
                    ColumnEntry {
                        canonical: (*name).to_owned(),
                        role: ColumnRole::CompilerProtected,
                    },
                )
            })
            .collect()
    }

    fn role(&self, column: &str) -> Option<ColumnRole> {
        self.roles
            .get(&identifier_key(column))
            .map(|entry| entry.role)
    }

    fn is_declared_writable_list(&self, column: &str) -> bool {
        self.role(column) == Some(ColumnRole::WritableList { declared: true })
    }

    /// The columns whose values the script may not change.
    fn owned(&self) -> Vec<String> {
        self.roles
            .values()
            .filter(|entry| entry.role.is_owned())
            .map(|entry| entry.canonical.clone())
            .collect()
    }

    fn writable_fields(&self) -> impl Iterator<Item = (&String, ColumnRole)> {
        self.roles
            .values()
            .filter(|entry| entry.role.is_writable())
            .map(|entry| (&entry.canonical, entry.role))
    }

    fn refuse_owned(&self, column: &str, what: &str) -> PlanError {
        let name = self.name;
        let message = match self.role(column) {
            Some(ColumnRole::DeclaredReadOnly) => format!(
                "the script {what} declared field `{name}`.`{column}`; declared fields are \
                 read-only with --spec-template (run apply without it to edit them as text)"
            ),
            _ => format!(
                "the script {what} protected column `{name}`.`{column}`; apply owns the \
                 `__okf_*` columns"
            ),
        };
        PlanError::Contract(message)
    }
}

fn is_reserved(name: &str) -> bool {
    name.get(..OKF_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(OKF_PREFIX))
}

fn text(value: Option<&Value>) -> DbValue {
    match value {
        Some(Value::String(text)) => DbValue::Text(text.clone()),
        _ => DbValue::Null,
    }
}

fn json_list(items: impl IntoIterator<Item = Option<String>>) -> DbValue {
    let items: Vec<Value> = items
        .into_iter()
        .map(|item| item.map_or(Value::Null, Value::String))
        .collect();
    DbValue::Text(Value::Array(items).to_string())
}

fn protected_values(concept: &PlannedConcept) -> Vec<DbValue> {
    vec![
        DbValue::Text(concept.path.clone()),
        DbValue::Text(concept.concept_id.clone()),
        DbValue::Text(concept.concept_id.clone()),
        DbValue::Text(concept.body.clone()),
        json_list(split_lines(&concept.body).map(|line| Some(line.to_owned()))),
        DbValue::Text(concept.frontmatter_text.clone()),
    ]
}

fn placeholder(sql_type: &str) -> &'static str {
    if sql_type == "VARCHAR[]" {
        "CAST(CAST(? AS JSON) AS VARCHAR[])"
    } else {
        "?"
    }
}

fn insert(
    connection: &Connection,
    table: &str,
    columns: &[(String, String)],
    rows: impl IntoIterator<Item = Vec<DbValue>>,
) -> Result<(), PlanError> {
    let names: Vec<String> = columns.iter().map(|(name, _)| quote_ident(name)).collect();
    let marks: Vec<&str> = columns.iter().map(|(_, kind)| placeholder(kind)).collect();
    let mut statement = connection.prepare(&format!(
        "INSERT INTO {} ({}) VALUES ({})",
        quote_ident(table),
        names.join(", "),
        marks.join(", ")
    ))?;
    for row in rows {
        statement.execute(duckdb::params_from_iter(row))?;
    }
    Ok(())
}

/// Whether `value` is a flat list of strings/nulls.
fn flat_list(value: &Value) -> bool {
    matches!(value, Value::Array(items) if items.iter().all(|item| matches!(item, Value::String(_) | Value::Null)))
}

fn raw_list(value: Option<&Value>) -> DbValue {
    let Some(Value::Array(items)) = value else {
        return DbValue::Null;
    };
    let strings: Option<Vec<Option<String>>> = items
        .iter()
        .map(|item| match item {
            Value::String(text) => Some(Some(text.clone())),
            Value::Null => Some(None),
            _ => None,
        })
        .collect();
    strings.map_or(DbValue::Null, json_list)
}

fn declared_entry<'f>(
    frontmatter: &'f Map<String, Value>,
    field: &str,
) -> Option<(&'f String, &'f Value)> {
    let wanted = identifier_key(field);
    frontmatter
        .iter()
        .find(|(key, _)| identifier_key(key) == wanted)
}

fn declared_value<'f>(frontmatter: &'f Map<String, Value>, field: &str) -> Option<&'f Value> {
    declared_entry(frontmatter, field).map(|(_, value)| value)
}

fn create(connection: &Connection, name: &str, columns: &[String]) -> Result<(), PlanError> {
    connection
        .execute_batch(&format!(
            "CREATE TABLE {} ({})",
            quote_ident(name),
            columns.join(", ")
        ))
        .map_err(|error| {
            let message = error.to_string().to_ascii_lowercase();
            if message.contains("already exists") || message.contains("duplicate column") {
                PlanError::Collision {
                    concept_type: name.to_owned(),
                    detail: error.to_string(),
                }
            } else {
                PlanError::Db(error)
            }
        })
}

fn materialize_plain(connection: &Connection, table: &TypeTable<'_>) -> Result<(), PlanError> {
    let mut columns: Vec<(String, String)> = PROTECTED
        .iter()
        .map(|(name, kind)| ((*name).to_owned(), (*kind).to_owned()))
        .collect();
    let writable: Vec<(&String, ColumnRole)> = table.writable_fields().collect();
    columns.extend(writable.iter().map(|(field, role)| {
        let kind = match role {
            ColumnRole::WritableList { .. } => "VARCHAR[]",
            _ => "VARCHAR",
        };
        ((*field).clone(), kind.to_owned())
    }));
    let definition: Vec<String> = columns
        .iter()
        .map(|(name, kind)| format!("{} {kind}", quote_ident(name)))
        .collect();
    create(connection, table.name, &definition)?;
    insert(
        connection,
        table.name,
        &columns,
        table.concepts.iter().map(|concept| {
            let mut row = protected_values(concept);
            row.extend(writable.iter().map(|(field, role)| match role {
                ColumnRole::WritableList { .. } => {
                    raw_list(concept.frontmatter.get(field.as_str()))
                }
                _ => text(concept.frontmatter.get(field.as_str())),
            }));
            row
        }),
    )
}

fn materialize_typed(
    connection: &Connection,
    table: &TypeTable<'_>,
    plan: &TypedTablePlan,
    declaration: &DeclaredSchema,
) -> Result<(), PlanError> {
    let mut definition: Vec<String> = PROTECTED
        .iter()
        .map(|(name, kind)| format!("{} {kind}", quote_ident(name)))
        .collect();
    let mut columns: Vec<(String, String)> = PROTECTED
        .iter()
        .map(|(name, kind)| ((*name).to_owned(), (*kind).to_owned()))
        .collect();
    let declared_columns: HashMap<String, _> = declaration
        .columns
        .iter()
        .map(|column| (identifier_key(&column.name), column))
        .collect();
    let writable_list_keys: HashSet<String> = table
        .roles
        .iter()
        .filter(|(_, entry)| entry.role == ColumnRole::WritableList { declared: true })
        .map(|(key, _)| key.clone())
        .collect();
    for field in &plan.fields {
        match field {
            TypedField::Undeclared { name } => {
                definition.push(format!("{} VARCHAR", quote_ident(name)));
                columns.push((name.clone(), "VARCHAR".to_owned()));
            }
            TypedField::Declared {
                name,
                raw_name,
                logical_type,
                ..
            } => {
                let raw_type = logical_type.raw_sql_type();
                if table.is_declared_writable_list(name) {
                    let nullable = declared_columns
                        .get(&identifier_key(name))
                        .is_none_or(|column| column.nullable);
                    definition.push(format!(
                        "{} {}{}",
                        quote_ident(name),
                        logical_type.sql,
                        if nullable { "" } else { " NOT NULL" }
                    ));
                    columns.push((name.clone(), raw_type.to_owned()));
                } else {
                    definition.push(format!("{} {raw_type}", quote_ident(raw_name)));
                    definition.push(format!(
                        "{} {} GENERATED ALWAYS AS (TRY_CAST({} AS {})) VIRTUAL",
                        quote_ident(name),
                        logical_type.sql,
                        quote_ident(raw_name),
                        logical_type.sql
                    ));
                    columns.push((raw_name.clone(), raw_type.to_owned()));
                }
            }
        }
    }
    definition.extend(
        declaration
            .checks
            .iter()
            .filter(|check| {
                !check.columns.is_empty()
                    && check
                        .columns
                        .iter()
                        .all(|column| writable_list_keys.contains(&identifier_key(column)))
            })
            .map(|check| format!("CHECK ({})", check.expression)),
    );
    create(connection, table.name, &definition)?;
    insert(
        connection,
        table.name,
        &columns,
        table.concepts.iter().map(|concept| {
            let mut row = protected_values(concept);
            row.extend(plan.fields.iter().map(|field| match field {
                TypedField::Undeclared { name } => text(concept.frontmatter.get(name)),
                TypedField::Declared { name, .. } if table.is_declared_writable_list(name) => {
                    raw_list(declared_value(&concept.frontmatter, name))
                }
                TypedField::Declared {
                    name, logical_type, ..
                } => crate::typed::raw_value(
                    declared_value(&concept.frontmatter, name),
                    logical_type,
                ),
            }));
            row
        }),
    )
}

/// The columns of the persistent table `main.<table>`, or `None` if it is gone.
fn columns(connection: &Connection, table: &str) -> Result<Option<Vec<String>>, PlanError> {
    let names: Vec<String> = connection
        .prepare(
            "SELECT c.column_name FROM duckdb_columns() c \
             JOIN duckdb_tables() t \
               ON c.database_oid = t.database_oid \
              AND c.schema_oid = t.schema_oid \
              AND c.table_oid = t.table_oid \
             WHERE t.database_name = current_database() \
               AND t.schema_name = 'main' \
               AND NOT t.temporary \
               AND t.table_name = ? \
             ORDER BY c.column_index",
        )?
        .query_map([table], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    Ok((!names.is_empty()).then_some(names))
}

/// Every row of the persistent table `main.<table>` as text, keyed by concept id.
fn rows(
    connection: &Connection,
    table: &str,
    names: &[String],
) -> Result<BTreeMap<String, Vec<Option<String>>>, PlanError> {
    let qualified = Schema::current(connection, "main")?.table(table);
    let select: Vec<String> = names
        .iter()
        .map(|name| format!("CAST({} AS VARCHAR)", quote_ident(name)))
        .collect();
    let mut statement = connection.prepare(&format!(
        "SELECT CAST(\"__okf_concept_id\" AS VARCHAR), {} FROM {qualified}",
        select.join(", "),
    ))?;
    let mut out = BTreeMap::new();
    let mut result = statement.query([])?;
    while let Some(row) = result.next()? {
        let id: Option<String> = row.get(0)?;
        let values = (0..names.len())
            .map(|index| row.get(index + 1))
            .collect::<Result<Vec<Option<String>>, _>>()?;
        if out.insert(id.unwrap_or_default(), values).is_some() {
            return Err(PlanError::Contract(format!(
                "the script duplicated rows of `{table}`; apply edits fields, not rows"
            )));
        }
    }
    Ok(out)
}

fn normalize_list_json(text: &str, table: &str, column: &str) -> Result<Value, PlanError> {
    let parsed: Value = serde_json::from_str(text).map_err(|_| {
        PlanError::Contract(format!(
            "`{table}`.`{column}` did not serialize as a JSON list"
        ))
    })?;
    let Value::Array(items) = parsed else {
        return Err(PlanError::Contract(format!(
            "`{table}`.`{column}` is not a flat list"
        )));
    };
    let mut normalized = Vec::with_capacity(items.len());
    for item in items {
        normalized.push(match item {
            Value::String(text) => Value::String(text),
            Value::Null => Value::Null,
            Value::Bool(value) => Value::String(value.to_string()),
            Value::Number(value) => Value::String(value.to_string()),
            _ => {
                return Err(PlanError::Contract(format!(
                    "`{table}`.`{column}` became a nested or structured list; apply only writes flat scalar lists"
                )));
            }
        });
    }
    Ok(Value::Array(normalized))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FinalColumnKind {
    Scalar,
    FlatList,
    UnsupportedStructured,
}

fn classify_final_column(data_type: &str) -> FinalColumnKind {
    match LogicalType::from_catalog(data_type, None, None).raw_carrier() {
        RawCarrier::ScalarText => FinalColumnKind::Scalar,
        RawCarrier::FlatListJson => FinalColumnKind::FlatList,
        RawCarrier::StructuredJson => FinalColumnKind::UnsupportedStructured,
    }
}

/// Every writable row from the persistent table `main.<table>`, preserving flat list values as arrays.
fn writable_rows(
    connection: &Connection,
    table: &str,
    names: &[String],
) -> Result<BTreeMap<String, Vec<Option<Value>>>, PlanError> {
    let qualified = Schema::current(connection, "main")?.table(table);
    let types: HashMap<String, String> = connection
        .prepare(
            "SELECT c.column_name, c.data_type FROM duckdb_columns() c \
             JOIN duckdb_tables() t \
               ON c.database_oid = t.database_oid \
              AND c.schema_oid = t.schema_oid \
              AND c.table_oid = t.table_oid \
             WHERE t.database_name = current_database() \
               AND t.schema_name = 'main' \
               AND NOT t.temporary \
               AND t.table_name = ?",
        )?
        .query_map([table], |row| {
            let name: String = row.get(0)?;
            let data_type: String = row.get(1)?;
            Ok((identifier_key(&name), data_type))
        })?
        .collect::<Result<_, _>>()?;
    let mut column_kinds = Vec::with_capacity(names.len());
    for name in names {
        let data_type = types.get(&identifier_key(name)).map_or("", String::as_str);
        let kind = classify_final_column(data_type);
        if kind == FinalColumnKind::UnsupportedStructured {
            return Err(PlanError::Contract(format!(
                "`{table}`.`{name}` has structured type `{data_type}`; apply only writes scalars \
                 and flat scalar lists"
            )));
        }
        column_kinds.push(kind);
    }
    let select: Vec<String> = names
        .iter()
        .zip(&column_kinds)
        .map(|(name, kind)| match kind {
            FinalColumnKind::FlatList => format!("CAST(to_json({}) AS VARCHAR)", quote_ident(name)),
            FinalColumnKind::Scalar => format!("CAST({} AS VARCHAR)", quote_ident(name)),
            FinalColumnKind::UnsupportedStructured => unreachable!(),
        })
        .collect();
    let mut statement = connection.prepare(&format!(
        "SELECT CAST(\"__okf_concept_id\" AS VARCHAR), {} FROM {qualified}",
        select.join(", "),
    ))?;
    let mut out = BTreeMap::new();
    let mut result = statement.query([])?;
    while let Some(row) = result.next()? {
        let id: Option<String> = row.get(0)?;
        let mut values = Vec::with_capacity(names.len());
        for (index, (name, kind)) in names.iter().zip(&column_kinds).enumerate() {
            let raw: Option<String> = row.get(index + 1)?;
            values.push(match (raw, kind) {
                (None, _) => None,
                (Some(value), FinalColumnKind::Scalar) => Some(Value::String(value)),
                (Some(value), FinalColumnKind::FlatList) => {
                    Some(normalize_list_json(&value, table, name)?)
                }
                (Some(_), FinalColumnKind::UnsupportedStructured) => unreachable!(),
            });
        }
        if out.insert(id.unwrap_or_default(), values).is_some() {
            return Err(PlanError::Contract(format!(
                "the script duplicated rows of `{table}`; apply edits fields, not rows"
            )));
        }
    }
    Ok(out)
}

/// A materialized, snapshotted, and locked apply sandbox ready to run the
/// caller's SQL script once.
struct SnapshottedSandbox<'a> {
    sandbox: LockedSandbox,
    tables: Vec<TypeTable<'a>>,
    before: Vec<BTreeMap<String, Vec<Option<String>>>>,
}

impl<'a> SnapshottedSandbox<'a> {
    fn capture_and_lock(
        db: MaterializingDb,
        tables: Vec<TypeTable<'a>>,
    ) -> Result<Self, PlanError> {
        let before: Vec<BTreeMap<String, Vec<Option<String>>>> = tables
            .iter()
            .map(|table| rows(db.connection(), table.name, &table.owned()))
            .collect::<Result<_, _>>()?;
        let sandbox = db.lock()?;
        Ok(Self {
            sandbox,
            tables,
            before,
        })
    }

    fn execute_and_compile(self, sql: &str) -> Result<Vec<ConceptChanges>, PlanError> {
        self.sandbox
            .execute_script(sql)
            .map_err(PlanError::Script)?;
        let mut changes = Vec::new();
        for (table, owned_before) in self.tables.iter().zip(self.before) {
            changes.extend(compile(self.sandbox.connection(), table, &owned_before)?);
        }
        changes.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(changes)
    }
}

/// Plan an apply: run `sql` over `concepts` and read the changes back.
pub fn plan_apply(
    root: &Path,
    concepts: &[PlannedConcept],
    sql: &str,
    spec_template: Option<&str>,
) -> Result<Vec<ConceptChanges>, PlanError> {
    let mut by_type: BTreeMap<&str, Vec<&PlannedConcept>> = BTreeMap::new();
    for concept in concepts {
        by_type
            .entry(concept.concept_type.as_str())
            .or_default()
            .push(concept);
    }
    let mut type_owners: HashMap<String, &str> = HashMap::new();
    for &name in by_type.keys() {
        let key = identifier_key(name);
        if let Some(previous) = type_owners.insert(key, name)
            && previous != name
        {
            return Err(PlanError::Collision {
                concept_type: name.to_owned(),
                detail: format!("concept type `{name}` collides with `{previous}`"),
            });
        }
    }
    let declarations = match spec_template {
        Some(template) => {
            let template = SpecTemplate::new(template).map_err(PlanError::SpecTemplate)?;
            discover_declared_schemas(root, by_type.keys().copied(), template)
                .map_err(PlanError::Declared)?
        }
        None => BTreeMap::new(),
    };
    let db = MaterializingDb::open_in_memory()?;
    // Typed columns cast in UTC, whatever the session would say.
    db.connection().execute_batch("SET TimeZone = 'UTC'")?;
    let mut tables = Vec::with_capacity(by_type.len());
    for (name, members) in by_type {
        let mut observed: BTreeMap<String, ObservedField> = BTreeMap::new();
        for concept in &members {
            for (key, value) in &concept.frontmatter {
                if is_reserved(key) {
                    return Err(PlanError::ReservedField {
                        concept_type: name.to_owned(),
                        field: key.clone(),
                    });
                }
                let folded = identifier_key(key);
                let entry = observed.entry(folded).or_insert_with(|| ObservedField {
                    canonical: key.clone(),
                    shape: ObservedShape::NullOnly,
                    conflict: None,
                });
                if entry.canonical != *key && entry.conflict.is_none() {
                    entry.conflict = Some(key.clone());
                }
                entry.shape.observe(value);
            }
        }
        let table = match declarations.get(name) {
            None => {
                let table = TypeTable::new_plain(name, members, observed)?;
                materialize_plain(db.connection(), &table)?;
                table
            }
            Some(declaration) => {
                let rows: Vec<ConceptRow<'_>> = members
                    .iter()
                    .map(|concept| ConceptRow {
                        path: &concept.path,
                        concept_id: &concept.concept_id,
                        logical_key: &concept.concept_id,
                        body: &concept.body,
                        frontmatter: concept.frontmatter.clone(),
                    })
                    .collect();
                let plan =
                    compile_plan(name, &rows, declaration).map_err(|error| PlanError::Typed {
                        concept_type: name.to_owned(),
                        error,
                    })?;
                let table = TypeTable::new_declared(name, members, observed, &plan);
                materialize_typed(db.connection(), &table, &plan, declaration)?;
                table
            }
        };
        tables.push(table);
    }
    SnapshottedSandbox::capture_and_lock(db, tables)?.execute_and_compile(sql)
}

/// Read one type's final table back as field changes.
fn compile(
    connection: &Connection,
    table: &TypeTable<'_>,
    owned_before: &BTreeMap<String, Vec<Option<String>>>,
) -> Result<Vec<ConceptChanges>, PlanError> {
    let name = table.name;
    let Some(final_columns) = columns(connection, name)? else {
        return Err(PlanError::Contract(format!(
            "the script dropped or renamed the table of type `{name}`"
        )));
    };
    let present: HashSet<&str> = final_columns.iter().map(String::as_str).collect();
    let owned = table.owned();
    if let Some(column) = owned
        .iter()
        .find(|column| !present.contains(column.as_str()))
    {
        return Err(table.refuse_owned(column, "removed"));
    }
    let structured: HashMap<&str, &String> = table
        .roles
        .iter()
        .filter(|(_, entry)| entry.role == ColumnRole::NonWritableStructured)
        .map(|(key, entry)| (key.as_str(), &entry.canonical))
        .collect();
    let owned_names: HashSet<&str> = owned.iter().map(String::as_str).collect();
    let mut writable = Vec::new();
    for column in &final_columns {
        if owned_names.contains(column.as_str()) {
            continue;
        }
        if is_reserved(column) {
            return Err(PlanError::Contract(format!(
                "`{name}`.`{column}` is in the reserved __okf_ namespace"
            )));
        }
        if let Some(field) = structured.get(identifier_key(column).as_str()) {
            return Err(PlanError::Contract(format!(
                "`{name}`.`{column}` would overwrite `{field}`, a structured (list or \
                 mapping) field, which apply cannot write"
            )));
        }
        writable.push(column.clone());
    }
    let owned_after = rows(connection, name, &owned)?;
    if owned_after.len() != owned_before.len() || owned_after.keys().ne(owned_before.keys()) {
        return Err(PlanError::Contract(format!(
            "the script added or removed rows of `{name}`; apply edits fields, not rows"
        )));
    }
    for (id, values) in &owned_after {
        let original = &owned_before[id];
        if let Some(index) = (0..owned.len()).find(|&index| values[index] != original[index]) {
            return Err(table.refuse_owned(&owned[index], &format!("changed row `{id}` in")));
        }
    }
    let after = writable_rows(connection, name, &writable)?;
    let removed: Vec<&String> = table
        .writable_fields()
        .map(|(field, _)| field)
        .filter(|field| !present.contains(field.as_str()))
        .collect();
    let mut changes = Vec::new();
    for concept in &table.concepts {
        let mut fields: BTreeMap<String, Option<Value>> = BTreeMap::new();
        for field in &removed {
            if table.is_declared_writable_list(field.as_str()) {
                if let Some((authored_key, _)) = declared_entry(&concept.frontmatter, field) {
                    fields.insert(authored_key.clone(), None);
                }
            } else if concept.frontmatter.contains_key(field.as_str()) {
                fields.insert((*field).clone(), None);
            }
        }
        let values = &after[&concept.concept_id];
        for (column, value) in writable.iter().zip(values) {
            let (target_key, authored) = if table.is_declared_writable_list(column.as_str()) {
                match declared_entry(&concept.frontmatter, column) {
                    Some((key, value)) => (key.as_str(), Some(value)),
                    None => (column.as_str(), None),
                }
            } else {
                (column.as_str(), concept.frontmatter.get(column))
            };
            match (value, authored) {
                (Some(value), Some(old)) if value == old => {}
                (Some(value), _) => {
                    fields.insert(target_key.to_owned(), Some(value.clone()));
                }
                (None, Some(Value::Null)) | (None, None) => {}
                (None, Some(_)) => {
                    fields.insert(target_key.to_owned(), None);
                }
            }
        }
        if !fields.is_empty() {
            changes.push(ConceptChanges {
                path: concept.path.clone(),
                fields: fields.into_iter().collect(),
            });
        }
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn concept(path: &str, concept_type: &str, frontmatter: Value) -> PlannedConcept {
        let Value::Object(frontmatter) = frontmatter else {
            unreachable!()
        };
        PlannedConcept {
            path: path.to_owned(),
            concept_id: path.trim_end_matches(".md").to_owned(),
            concept_type: concept_type.to_owned(),
            frontmatter,
            frontmatter_text: String::new(),
            body: "text\n".to_owned(),
        }
    }

    fn notes() -> Vec<PlannedConcept> {
        vec![
            concept(
                "a.md",
                "Note",
                json!({"type": "Note", "status": "draft", "owner": "ana"}),
            ),
            concept(
                "b.md",
                "Note",
                json!({"type": "Note", "status": "final", "tags": ["x"], "meta": {"a": "b"}}),
            ),
            concept(
                "p.md",
                "Person",
                json!({"type": "Person", "name": "ana", "team": "core"}),
            ),
        ]
    }

    fn plan(sql: &str) -> Result<Vec<ConceptChanges>, PlanError> {
        plan_apply(Path::new("/nowhere"), &notes(), sql, None)
    }

    fn change(path: &str, fields: &[(&str, Option<&str>)]) -> ConceptChanges {
        ConceptChanges {
            path: path.to_owned(),
            fields: fields
                .iter()
                .map(|(name, value)| {
                    (
                        (*name).to_owned(),
                        value.map(|value| Value::String(value.to_owned())),
                    )
                })
                .collect(),
        }
    }

    fn list_change(path: &str, field: &str, items: &[&str]) -> ConceptChanges {
        ConceptChanges {
            path: path.to_owned(),
            fields: vec![(
                field.to_owned(),
                Some(Value::Array(
                    items
                        .iter()
                        .map(|item| Value::String((*item).to_owned()))
                        .collect(),
                )),
            )],
        }
    }

    #[test]
    fn an_update_sets_the_rows_it_changes() {
        assert_eq!(
            plan("UPDATE Note SET status = 'final' WHERE status = 'draft'").unwrap(),
            [change("a.md", &[("status", Some("final"))])]
        );
    }

    #[test]
    fn null_removes_and_a_dropped_column_removes_everywhere() {
        assert_eq!(
            plan("UPDATE Note SET owner = NULL").unwrap(),
            [change("a.md", &[("owner", None)])]
        );
        assert_eq!(
            plan("ALTER TABLE Note DROP COLUMN status").unwrap(),
            [
                change("a.md", &[("status", None)]),
                change("b.md", &[("status", None)])
            ]
        );
    }

    #[test]
    fn a_rename_moves_values_and_new_columns_add_fields() {
        assert_eq!(
            plan(
                "ALTER TABLE Note RENAME status TO state; \
                 ALTER TABLE Note ADD COLUMN reviewed INTEGER; \
                 UPDATE Note SET reviewed = 1 WHERE state = 'final'"
            )
            .unwrap(),
            [
                change("a.md", &[("state", Some("draft")), ("status", None)]),
                change(
                    "b.md",
                    &[
                        ("reviewed", Some("1")),
                        ("state", Some("final")),
                        ("status", None)
                    ]
                ),
            ]
        );
    }

    #[test]
    fn several_types_can_change_together() {
        assert_eq!(
            plan(
                "UPDATE Note SET owner = p.team FROM Person p WHERE Note.owner = p.name; \
                 UPDATE Person SET team = 'platform'"
            )
            .unwrap(),
            [
                change("a.md", &[("owner", Some("core"))]),
                change("p.md", &[("team", Some("platform"))]),
            ]
        );
    }

    #[test]
    fn rows_owned_columns_and_list_fields_are_off_limits() {
        for (sql, expected) in [
            (
                "DELETE FROM Note WHERE status = 'draft'",
                "added or removed rows",
            ),
            (
                "INSERT INTO Person (__okf_concept_id) VALUES ('x')",
                "added or removed rows",
            ),
            (
                "UPDATE Note SET __okf_body = 'x'",
                "protected column `Note`.`__okf_body`",
            ),
            (
                "ALTER TABLE Note ADD COLUMN meta VARCHAR",
                "structured (list or mapping)",
            ),
            (
                "ALTER TABLE Note ADD COLUMN __okf_mine VARCHAR",
                "reserved __okf_",
            ),
            ("DROP TABLE Person", "dropped or renamed the table"),
            ("SELECT * FROM read_csv('/etc/hosts')", "script failed"),
        ] {
            let message = plan(sql).unwrap_err().to_string();
            assert!(message.contains(expected), "{sql}: {message}");
        }
    }

    #[test]
    fn flat_lists_are_writable_and_list_functions_round_trip() {
        assert_eq!(
            plan("UPDATE Note SET tags = list_append(tags, 'y') WHERE tags IS NOT NULL").unwrap(),
            [list_change("b.md", "tags", &["x", "y"])]
        );
    }

    #[test]
    fn nothing_changed_is_an_empty_plan() {
        assert!(plan("UPDATE Note SET status = status").unwrap().is_empty());
        assert!(plan("CREATE TABLE scratch AS SELECT 1").unwrap().is_empty());
    }

    #[test]
    fn the_sugar_quotes_what_it_interpolates() {
        assert_eq!(
            sugar_sql("Nota Técnica", "st\"atus", "it's", "b"),
            "UPDATE \"Nota Técnica\" SET \"st\"\"atus\" = 'b' WHERE \"st\"\"atus\" = 'it''s'"
        );
    }

    #[test]
    fn undeclared_flat_list_on_declared_type_cannot_be_overwritten_via_add_column() {
        let dir = std::env::temp_dir().join(format!("okf-apply-flat-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("specs")).unwrap();
        std::fs::write(
            dir.join("specs/rotina.schema.sql"),
            "CREATE TABLE \"Rotina\" (custo DECIMAL(18,2), Tags VARCHAR[]);\n",
        )
        .unwrap();

        let items = vec![
            concept(
                "r1.md",
                "Rotina",
                json!({
                    "type": "Rotina",
                    "custo": "10.50",
                    "tags": ["1", "2"],
                    "extra_list": ["a", "b"]
                }),
            ),
            concept(
                "r2.md",
                "Rotina",
                json!({
                    "type": "Rotina",
                    "custo": "20.00"
                }),
            ),
        ];

        // Bypass attempt: add a scalar column matching the undeclared flat list `extra_list`.
        let err = plan_apply(
            &dir,
            &items,
            "ALTER TABLE \"Rotina\" ADD COLUMN extra_list VARCHAR; UPDATE \"Rotina\" SET extra_list = 'boom'",
            Some("specs/{slug}.md"),
        )
        .unwrap_err()
        .to_string();
        assert!(
            err.contains("structured (list or mapping)"),
            "expected structured refusal, got: {err}"
        );

        // Case-insensitive match on declared list column `Tags` authored as `tags`.
        let list_ok = plan_apply(
            &dir,
            &items,
            "UPDATE \"Rotina\" SET Tags = list_append(Tags, '3') WHERE Tags IS NOT NULL",
            Some("specs/{slug}.md"),
        )
        .unwrap();
        assert_eq!(list_ok, [list_change("r1.md", "tags", &["1", "2", "3"])]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn declared_nested_and_malformed_lists_stay_read_only_on_noop() {
        let dir =
            std::env::temp_dir().join(format!("okf-apply-nested-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("specs")).unwrap();
        std::fs::write(
            dir.join("specs/rotina.schema.sql"),
            "CREATE TABLE \"Rotina\" (matrix VARCHAR[][], tags VARCHAR[]);\n",
        )
        .unwrap();
        let items = vec![concept(
            "r1.md",
            "Rotina",
            json!({
                "type": "Rotina",
                "matrix": [["a", "b"]],
                "tags": "not-a-list"
            }),
        )];
        let changes = plan_apply(&dir, &items, "SELECT 1", Some("specs/{slug}.md")).unwrap();
        assert!(changes.is_empty(), "expected no-op, got: {changes:?}");

        let err = plan_apply(
            &dir,
            &items,
            "UPDATE \"Rotina\" SET matrix = [['x']]",
            Some("specs/{slug}.md"),
        )
        .unwrap_err();
        assert!(
            matches!(err, PlanError::Script(_) | PlanError::Contract(_)),
            "{err:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn temp_shadowing_views_and_structured_columns_are_rejected() {
        // Temp table shadowing main.Note must not affect diffs.
        let noop = plan(
            "CREATE TEMP TABLE Note AS SELECT 'x'::VARCHAR AS \"__okf_concept_id\"; \
             DELETE FROM temp.main.Note;",
        )
        .unwrap();
        assert!(noop.is_empty());

        // Replacing persistent table with a VIEW must fail cleanly.
        let view_err = plan("DROP TABLE Note; CREATE VIEW Note AS SELECT 1 AS x;").unwrap_err();
        assert!(
            matches!(view_err, PlanError::Contract(ref msg) if msg.contains("dropped or renamed")),
            "{view_err:?}"
        );

        // Structured/array final columns must be rejected.
        for sql in [
            "ALTER TABLE Note ADD COLUMN s STRUCT(a INT)",
            "ALTER TABLE Note ADD COLUMN arr INT[2]",
            "ALTER TABLE Note ADD COLUMN mat VARCHAR[][]",
        ] {
            let err = plan(sql).unwrap_err();
            assert!(
                matches!(err, PlanError::Contract(ref msg) if msg.contains("structured type")),
                "{sql}: {err:?}"
            );
        }
    }

    #[test]
    fn case_colliding_types_and_plain_fields_are_rejected() {
        let type_collision = vec![
            concept("a.md", "Note", json!({"type": "Note"})),
            concept("b.md", "note", json!({"type": "note"})),
        ];
        let err = plan_apply(Path::new("/nowhere"), &type_collision, "SELECT 1", None).unwrap_err();
        assert!(matches!(err, PlanError::Collision { .. }), "{err:?}");

        let field_collision = vec![concept(
            "a.md",
            "Note",
            json!({"type": "Note", "status": "draft", "Status": "final"}),
        )];
        let err =
            plan_apply(Path::new("/nowhere"), &field_collision, "SELECT 1", None).unwrap_err();
        assert!(matches!(err, PlanError::Collision { .. }), "{err:?}");
    }
}
