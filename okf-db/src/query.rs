//! `okf-parser sql` and `Bundle.sql()`: one read-only query over a bundle.
//!
//! The bundle is materialized into a fresh in-memory database, the same
//! tables `okf-parser duckdb` writes (`okf.concepts`, `okf.links`,
//! `okf.reserved`, `okf.diagnostics`, and with a spec template each declared
//! type in `okf_types`), both on the search path. External access is then
//! switched off and locked: the query sees the bundle and nothing else, so it
//! cannot read or write files, reach the network or load extensions.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use duckdb::Connection;
use duckdb::types::{TimeUnit, Value as DbValue};
use okf_engine::BundleData;
use okf_engine::specs::{SpecTemplate, SpecTemplateError};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::catalog::Schema;
use crate::declared::{DeclaredSchema, DeclaredSchemaError, discover_declared_schemas};
use crate::export::fill_tables;
use crate::typed::{TypedTableError, materialize_typed_tables};

/// Why a query produced no rows.
#[derive(Debug)]
pub enum QueryError {
    SpecTemplate(SpecTemplateError),
    Declared(DeclaredSchemaError),
    Typed(TypedTableError),
    /// The query itself is not valid, or failed while running.
    Query(duckdb::Error),
    /// The statement is valid but is not one query returning rows.
    NotAQuery,
    /// DuckDB failed while materializing the bundle.
    Db(duckdb::Error),
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SpecTemplate(error) => error.fmt(f),
            Self::Declared(error) => error.fmt(f),
            Self::Typed(error) => error.fmt(f),
            Self::Query(error) => write!(f, "query failed: {error}"),
            Self::NotAQuery => f.write_str(
                "sql runs one read-only query (SELECT, WITH, FROM ..., VALUES); \
                 this statement is not one",
            ),
            Self::Db(error) => write!(f, "DuckDB: {error}"),
        }
    }
}

impl std::error::Error for QueryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::SpecTemplate(error) => Some(error),
            Self::Declared(error) => Some(error),
            Self::Typed(error) => Some(error),
            Self::Query(error) | Self::Db(error) => Some(error),
            Self::NotAQuery => None,
        }
    }
}

impl From<duckdb::Error> for QueryError {
    fn from(error: duckdb::Error) -> Self {
        Self::Db(error)
    }
}

/// One result column and its DuckDB type, as `DESCRIBE` spells it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Column {
    pub name: String,
    #[serde(rename = "type")]
    pub sql_type: String,
}

/// A query's answer. Values are JSON: numbers and strings as they are,
/// `HUGEINT` and `DECIMAL` as strings (JSON numbers would round them),
/// temporal values as ISO 8601 strings (`TIMESTAMP WITH TIME ZONE` with
/// `+00:00`), `BLOB` as hex, lists as arrays, structs as objects, maps as
/// `[key, value]` pairs. `columns` says how to read each one back.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QueryResult {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Value>>,
    /// Whether `limit` cut the rows short.
    pub truncated: bool,
}

/// What to materialize before running the query.
#[derive(Debug, Clone, Copy, Default)]
pub struct QueryOptions<'a> {
    /// Also materialize each declared type in `okf_types`.
    pub spec_template: Option<&'a str>,
    /// Return at most this many rows.
    pub limit: Option<usize>,
}

fn declarations(
    data: &BundleData,
    spec_template: Option<&str>,
) -> Result<BTreeMap<String, DeclaredSchema>, QueryError> {
    let Some(template) = spec_template else {
        return Ok(BTreeMap::new());
    };
    let template = SpecTemplate::new(template).map_err(QueryError::SpecTemplate)?;
    let mut types: Vec<&str> = data
        .concepts
        .iter()
        .map(|concept| concept.concept_type.as_str())
        .filter(|concept_type| !concept_type.is_empty())
        .collect();
    types.sort_unstable();
    types.dedup();
    discover_declared_schemas(Path::new(&data.root), types, template).map_err(QueryError::Declared)
}

/// An unlocked in-memory DuckDB connection while bundle tables are being materialized.
pub(crate) struct MaterializingDb(Connection);

impl MaterializingDb {
    pub(crate) fn open_in_memory() -> Result<Self, duckdb::Error> {
        Connection::open_in_memory().map(Self)
    }

    pub(crate) fn connection(&self) -> &Connection {
        &self.0
    }

    /// Disable external access and lock DuckDB configuration before any caller SQL runs.
    pub(crate) fn lock(self) -> Result<LockedSandbox, duckdb::Error> {
        self.0.execute_batch(
            "SET enable_external_access = false;
             SET autoinstall_known_extensions = false;
             SET autoload_known_extensions = false;
             SET lock_configuration = true;",
        )?;
        Ok(LockedSandbox(self.0))
    }
}

/// A DuckDB sandbox whose external access and configuration are permanently locked.
pub(crate) struct LockedSandbox(Connection);

impl LockedSandbox {
    pub(crate) fn connection(&self) -> &Connection {
        &self.0
    }

    pub(crate) fn execute_script(&self, sql: &str) -> Result<(), duckdb::Error> {
        self.0.execute_batch(sql)
    }

    /// Prepare one query and verify via `DESCRIBE` that it is a single read-only query.
    pub(crate) fn prepare_read_only<'c>(
        &'c self,
        raw_query: &str,
    ) -> Result<VerifiedReadOnlyQuery<'c>, QueryError> {
        let query = statement(raw_query);
        // Prepared first, so a mistake is reported against the caller's own text.
        let prepared = self.0.prepare(query).map_err(QueryError::Query)?;
        let columns = describe(&self.0, query)?;
        Ok(VerifiedReadOnlyQuery { prepared, columns })
    }
}

/// A query verified to be a single read-only statement over a locked sandbox.
pub(crate) struct VerifiedReadOnlyQuery<'c> {
    prepared: duckdb::Statement<'c>,
    columns: Vec<Column>,
}

impl VerifiedReadOnlyQuery<'_> {
    pub(crate) fn execute(mut self, limit: Option<usize>) -> Result<QueryResult, QueryError> {
        let encode_types: Vec<EncodeType> = self
            .columns
            .iter()
            .map(|column| parse_encode_type(&column.sql_type))
            .collect();
        let mut rows = self.prepared.query([]).map_err(QueryError::Query)?;
        let mut out = Vec::new();
        let mut truncated = false;
        while let Some(row) = rows.next().map_err(QueryError::Query)? {
            if limit.is_some_and(|limit| out.len() >= limit) {
                truncated = true;
                break;
            }
            let mut cells = Vec::with_capacity(self.columns.len());
            for (index, encode_type) in encode_types.iter().enumerate() {
                let value: DbValue = row.get(index).map_err(QueryError::Query)?;
                cells.push(encode(value, encode_type));
            }
            out.push(cells);
        }
        Ok(QueryResult {
            columns: self.columns,
            rows: out,
            truncated,
        })
    }
}

/// The bundle as tables in a locked-down in-memory database.
fn materialize(
    data: &BundleData,
    spec_template: Option<&str>,
) -> Result<LockedSandbox, QueryError> {
    let declared = declarations(data, spec_template)?;
    let db = MaterializingDb::open_in_memory()?;
    db.connection().execute_batch("SET TimeZone = 'UTC';")?;
    let base = Schema::current(db.connection(), "okf")?;
    let typed = base.sibling("okf_types");
    db.connection().execute_batch(&format!(
        "CREATE SCHEMA {}; CREATE SCHEMA {};",
        base.sql(),
        typed.sql()
    ))?;
    fill_tables(db.connection(), &base, data)?;
    if !declared.is_empty() {
        materialize_typed_tables(db.connection(), data, &typed, &declared, false)
            .map_err(QueryError::Typed)?;
    }
    db.connection()
        .execute_batch("SET search_path = 'okf,okf_types';")?;
    Ok(db.lock()?)
}

fn statement(query: &str) -> &str {
    query.trim().trim_end_matches(';').trim_end()
}

/// The query's columns. `DESCRIBE` only accepts a query, which is what
/// keeps `sql` to one read-only statement.
fn describe(connection: &Connection, query: &str) -> Result<Vec<Column>, QueryError> {
    let mut statement = connection
        .prepare(&format!("DESCRIBE {query}"))
        .map_err(|_| QueryError::NotAQuery)?;
    let columns = statement
        .query_map([], |row| {
            Ok(Column {
                name: row.get(0)?,
                sql_type: row.get(1)?,
            })
        })
        .map_err(QueryError::Query)?
        .collect::<Result<_, _>>()
        .map_err(QueryError::Query)?;
    Ok(columns)
}

/// Run one read-only `query` over `data`.
pub fn query_bundle(
    data: &BundleData,
    query: &str,
    options: QueryOptions<'_>,
) -> Result<QueryResult, QueryError> {
    let sandbox = materialize(data, options.spec_template)?;
    let verified = sandbox.prepare_read_only(query)?;
    verified.execute(options.limit)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum EncodeType {
    Timestamp {
        zoned: bool,
    },
    List(Box<EncodeType>),
    Struct(BTreeMap<String, EncodeType>),
    Map {
        key: Box<EncodeType>,
        value: Box<EncodeType>,
    },
    Union(Vec<EncodeType>),
    Other,
}

fn strip_call<'a>(sql: &'a str, prefix: &str) -> Option<&'a str> {
    if sql.len() < prefix.len() + 2 || !sql.ends_with(')') {
        return None;
    }
    let head = sql.get(..prefix.len())?;
    if !head.eq_ignore_ascii_case(prefix) || sql.as_bytes().get(prefix.len()) != Some(&b'(') {
        return None;
    }
    Some(&sql[prefix.len() + 1..sql.len() - 1])
}

fn split_top_level(input: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut in_quotes = false;
    let mut start = 0usize;
    let bytes = input.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                if in_quotes && bytes.get(i + 1) == Some(&b'"') {
                    i += 2;
                    continue;
                }
                in_quotes = !in_quotes;
            }
            b'(' if !in_quotes => depth += 1,
            b')' if !in_quotes => depth = depth.saturating_sub(1),
            b',' if !in_quotes && depth == 0 => {
                parts.push(input[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = input[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn parse_named_field(entry: &str) -> Option<(String, &str)> {
    let trimmed = entry.trim();
    if let Some(after_quote) = trimmed.strip_prefix('"') {
        let mut name = String::new();
        let bytes = after_quote.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'"' {
                if bytes.get(i + 1) == Some(&b'"') {
                    name.push('"');
                    i += 2;
                    continue;
                }
                let rest = after_quote[i + 1..].trim();
                return Some((name, rest));
            }
            let ch = after_quote[i..].chars().next()?;
            name.push(ch);
            i += ch.len_utf8();
        }
        None
    } else {
        let split = trimmed.find(char::is_whitespace)?;
        Some((trimmed[..split].to_owned(), trimmed[split..].trim()))
    }
}

fn parse_encode_type(sql_type: &str) -> EncodeType {
    let trimmed = sql_type.trim();
    if trimmed.ends_with(']')
        && let Some(open) = trimmed.rfind('[')
        && trimmed[open + 1..trimmed.len() - 1]
            .bytes()
            .all(|byte| byte.is_ascii_digit())
    {
        return EncodeType::List(Box::new(parse_encode_type(&trimmed[..open])));
    }
    if let Some(inner) = strip_call(trimmed, "STRUCT") {
        let mut fields = BTreeMap::new();
        for entry in split_top_level(inner) {
            if let Some((name, field_sql)) = parse_named_field(entry) {
                fields.insert(name, parse_encode_type(field_sql));
            }
        }
        return EncodeType::Struct(fields);
    }
    if let Some(inner) = strip_call(trimmed, "MAP") {
        let parts = split_top_level(inner);
        if let [key, value] = parts.as_slice() {
            return EncodeType::Map {
                key: Box::new(parse_encode_type(key)),
                value: Box::new(parse_encode_type(value)),
            };
        }
        return EncodeType::Other;
    }
    if let Some(inner) = strip_call(trimmed, "UNION") {
        let members = split_top_level(inner)
            .into_iter()
            .filter_map(parse_named_field)
            .map(|(_, member_sql)| parse_encode_type(member_sql))
            .collect();
        return EncodeType::Union(members);
    }
    let normalized = trimmed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_uppercase();
    match normalized.as_str() {
        "TIMESTAMPTZ" | "TIMESTAMP WITH TIME ZONE" => EncodeType::Timestamp { zoned: true },
        "TIMESTAMP"
        | "TIMESTAMP_S"
        | "TIMESTAMP_MS"
        | "TIMESTAMP_NS"
        | "TIMESTAMP WITHOUT TIME ZONE" => EncodeType::Timestamp { zoned: false },
        _ => EncodeType::Other,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TemporalValue<T> {
    NegInfinity,
    PosInfinity,
    Finite(T),
}

fn classify_date(days: i32) -> TemporalValue<i32> {
    if days == i32::MAX {
        TemporalValue::PosInfinity
    } else if days == i32::MIN || days == -i32::MAX {
        TemporalValue::NegInfinity
    } else {
        TemporalValue::Finite(days)
    }
}

fn classify_timestamp(unit: TimeUnit, value: i64) -> TemporalValue<i128> {
    if value == i64::MAX {
        return TemporalValue::PosInfinity;
    }
    if value == i64::MIN || value == -i64::MAX {
        return TemporalValue::NegInfinity;
    }
    let micros = match unit {
        TimeUnit::Second => i128::from(value) * 1_000_000,
        TimeUnit::Millisecond => i128::from(value) * 1_000,
        TimeUnit::Microsecond => i128::from(value),
        TimeUnit::Nanosecond => i128::from(value.div_euclid(1_000)),
    };
    TemporalValue::Finite(micros)
}

/// Howard Hinnant's proleptic Gregorian calendar conversion from days since 1970-01-01.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

fn format_date_days(days: i64) -> String {
    let (year, month, day) = civil_from_days(days);
    if year < 0 {
        format!("-{:04}-{month:02}-{day:02}", year.unsigned_abs())
    } else {
        format!("{year:04}-{month:02}-{day:02}")
    }
}

fn format_time_micros(total_micros: i64) -> String {
    let total_seconds = total_micros.div_euclid(1_000_000);
    let frac = total_micros.rem_euclid(1_000_000);
    let hours = total_seconds / 3_600;
    let minutes = (total_seconds % 3_600) / 60;
    let seconds = total_seconds % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}.{frac:06}")
}

fn micros(unit: TimeUnit, value: i64) -> i64 {
    match unit {
        TimeUnit::Second => value.saturating_mul(1_000_000),
        TimeUnit::Millisecond => value.saturating_mul(1_000),
        TimeUnit::Microsecond => value,
        TimeUnit::Nanosecond => value.div_euclid(1_000),
    }
}

fn float(value: f64) -> Value {
    serde_json::Number::from_f64(value).map_or_else(
        || {
            Value::String(if value.is_nan() {
                "NaN".into()
            } else if value > 0.0 {
                "Infinity".into()
            } else {
                "-Infinity".into()
            })
        },
        Value::Number,
    )
}

fn timestamp(unit: TimeUnit, value: i64, zoned: bool) -> Value {
    let total_micros = match classify_timestamp(unit, value) {
        TemporalValue::NegInfinity => return Value::String("-infinity".into()),
        TemporalValue::PosInfinity => return Value::String("infinity".into()),
        TemporalValue::Finite(micros) => micros,
    };
    const DAY_MICROS: i128 = 86_400_000_000;
    let days = total_micros.div_euclid(DAY_MICROS) as i64;
    let time_micros = total_micros.rem_euclid(DAY_MICROS) as i64;
    let text = format!(
        "{}T{}",
        format_date_days(days),
        format_time_micros(time_micros)
    );
    Value::String(if zoned { text + "+00:00" } else { text })
}

fn date(days: i32) -> Value {
    match classify_date(days) {
        TemporalValue::NegInfinity => Value::String("-infinity".into()),
        TemporalValue::PosInfinity => Value::String("infinity".into()),
        TemporalValue::Finite(days) => Value::String(format_date_days(i64::from(days))),
    }
}

fn time(unit: TimeUnit, value: i64) -> Value {
    let total = micros(unit, value);
    if total == 86_400_000_000 {
        return Value::String("24:00:00.000000".into());
    }
    if !(0..86_400_000_000).contains(&total) {
        return Value::Null;
    }
    Value::String(format_time_micros(total))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn union_member_type(value: &DbValue, members: &[EncodeType]) -> EncodeType {
    match value {
        DbValue::Timestamp(_, _) => {
            let mut saw_ts = false;
            let mut all_zoned = true;
            for member in members {
                if let EncodeType::Timestamp { zoned } = member {
                    saw_ts = true;
                    all_zoned &= *zoned;
                }
            }
            EncodeType::Timestamp {
                zoned: saw_ts && all_zoned,
            }
        }
        DbValue::List(_) | DbValue::Array(_) => members
            .iter()
            .find(|member| matches!(member, EncodeType::List(_)))
            .cloned()
            .unwrap_or(EncodeType::Other),
        DbValue::Struct(_) => members
            .iter()
            .find(|member| matches!(member, EncodeType::Struct(_)))
            .cloned()
            .unwrap_or(EncodeType::Other),
        DbValue::Map(_) => members
            .iter()
            .find(|member| matches!(member, EncodeType::Map { .. }))
            .cloned()
            .unwrap_or(EncodeType::Other),
        _ => EncodeType::Other,
    }
}

/// One DuckDB value as JSON (see [`QueryResult`]).
fn encode(value: DbValue, encode_type: &EncodeType) -> Value {
    match value {
        DbValue::Null => Value::Null,
        DbValue::Boolean(value) => Value::Bool(value),
        DbValue::TinyInt(value) => value.into(),
        DbValue::SmallInt(value) => value.into(),
        DbValue::Int(value) => value.into(),
        DbValue::BigInt(value) => value.into(),
        DbValue::UTinyInt(value) => value.into(),
        DbValue::USmallInt(value) => value.into(),
        DbValue::UInt(value) => value.into(),
        DbValue::UBigInt(value) => value.into(),
        DbValue::HugeInt(value) => Value::String(value.to_string()),
        DbValue::Float(value) => float(value.into()),
        DbValue::Double(value) => float(value),
        DbValue::Decimal(value) => Value::String(value.to_string()),
        DbValue::Timestamp(unit, value) => timestamp(
            unit,
            value,
            matches!(encode_type, EncodeType::Timestamp { zoned: true }),
        ),
        DbValue::Text(value) | DbValue::Enum(value) => Value::String(value),
        DbValue::Blob(value) => Value::String(hex(&value)),
        DbValue::Date32(days) => date(days),
        DbValue::Time64(unit, value) => time(unit, value),
        DbValue::Interval {
            months,
            days,
            nanos,
        } => serde_json::json!({"months": months, "days": days, "micros": nanos / 1_000}),
        DbValue::List(items) | DbValue::Array(items) => {
            let item_type = match encode_type {
                EncodeType::List(inner) => inner.as_ref(),
                _ => &EncodeType::Other,
            };
            Value::Array(
                items
                    .into_iter()
                    .map(|item| encode(item, item_type))
                    .collect(),
            )
        }
        DbValue::Struct(fields) => {
            let field_types = match encode_type {
                EncodeType::Struct(map) => Some(map),
                _ => None,
            };
            Value::Object(
                fields
                    .iter()
                    .map(|(name, item)| {
                        let child_type = field_types
                            .and_then(|map| map.get(name))
                            .unwrap_or(&EncodeType::Other);
                        (name.clone(), encode(item.clone(), child_type))
                    })
                    .collect::<Map<_, _>>(),
            )
        }
        DbValue::Map(entries) => {
            let (key_type, value_type) = match encode_type {
                EncodeType::Map { key, value } => (key.as_ref(), value.as_ref()),
                _ => (&EncodeType::Other, &EncodeType::Other),
            };
            Value::Array(
                entries
                    .iter()
                    .map(|(key, item)| {
                        Value::Array(vec![
                            encode(key.clone(), key_type),
                            encode(item.clone(), value_type),
                        ])
                    })
                    .collect(),
            )
        }
        DbValue::Union(inner) => {
            let member_type = match encode_type {
                EncodeType::Union(members) => union_member_type(&inner, members),
                other => other.clone(),
            };
            encode(*inner, &member_type)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okf_engine::ConceptRecord;

    fn bundle() -> BundleData {
        let concept = |path: &str, title: &str| ConceptRecord {
            concept_id: path.trim_end_matches(".md").to_owned(),
            logical_key: path.to_owned(),
            path: path.to_owned(),
            concept_type: "Note".to_owned(),
            title: Some(title.to_owned()),
            description: None,
            source_digest: String::new(),
            parsed_digest: String::new(),
            frontmatter_json: "{}".to_owned(),
            body: String::new(),
        };
        BundleData {
            root: std::env::temp_dir().display().to_string(),
            concepts: vec![concept("a.md", "A"), concept("b.md", "B")],
            reserved: Vec::new(),
            links: Vec::new(),
            diagnostics: Vec::new(),
            markdown_count: 2,
        }
    }

    fn run(sql: &str) -> Result<QueryResult, QueryError> {
        query_bundle(&bundle(), sql, QueryOptions::default())
    }

    #[test]
    fn the_bundle_tables_are_on_the_search_path() {
        let result = run("SELECT concept_id, title FROM concepts ORDER BY concept_id;").unwrap();
        assert_eq!(
            result.columns,
            [
                Column {
                    name: "concept_id".into(),
                    sql_type: "VARCHAR".into()
                },
                Column {
                    name: "title".into(),
                    sql_type: "VARCHAR".into()
                }
            ]
        );
        assert_eq!(result.rows, [["a", "A"], ["b", "B"]]);
        assert!(!result.truncated);
    }

    #[test]
    fn values_keep_their_precision_and_meaning() {
        let result = run(
            "SELECT 12.50::DECIMAL(9,2) AS d, 170141183460469231731687303715884105727::HUGEINT AS h, \
             DATE '2026-01-15' AS day, TIMESTAMP '2026-01-15 09:30:00.5' AS at, \
             TIMESTAMPTZ '2026-01-15 09:30:00+00' AS zoned, TIME '09:30:00' AS t, \
             'nan'::DOUBLE AS n, '\\x01\\xff'::BLOB AS b, [1, NULL] AS l, \
             {'k': 'v'} AS s, MAP {'a': 1} AS m",
        )
        .unwrap();
        assert_eq!(
            result.rows[0],
            [
                Value::from("12.50"),
                Value::from("170141183460469231731687303715884105727"),
                Value::from("2026-01-15"),
                Value::from("2026-01-15T09:30:00.500000"),
                Value::from("2026-01-15T09:30:00.000000+00:00"),
                Value::from("09:30:00.000000"),
                Value::from("NaN"),
                Value::from("01ff"),
                serde_json::json!([1, null]),
                serde_json::json!({"k": "v"}),
                serde_json::json!([["a", 1]]),
            ]
        );
        assert_eq!(result.columns[4].sql_type, "TIMESTAMP WITH TIME ZONE");
    }

    #[test]
    fn nested_timestamps_and_temporal_extremes_encode_accurately() {
        let result = run(
            "SELECT \
               {'local': TIMESTAMP '2026-01-15 09:30:00', 'utc': TIMESTAMPTZ '2026-01-15 09:30:00+00'} AS s, \
               {'a, b': TIMESTAMPTZ '2026-01-15 09:30:00+00', 'c\"d': TIMESTAMP '2026-01-15 09:30:00'} AS q, \
               MAP {TIMESTAMP '2026-01-15 09:30:00': TIMESTAMPTZ '2026-01-15 09:30:00+00'} AS m, \
               DATE 'infinity' AS dpos, \
               DATE '-infinity' AS dneg, \
               DATE '500000-01-01' AS dfar, \
               TIMESTAMP 'infinity' AS tpos, \
               TIMESTAMP '-infinity' AS tneg, \
               TIME '24:00:00' AS t24",
        )
        .unwrap();
        let row = &result.rows[0];
        assert_eq!(
            row[0],
            serde_json::json!({
                "local": "2026-01-15T09:30:00.000000",
                "utc": "2026-01-15T09:30:00.000000+00:00"
            })
        );
        assert_eq!(
            row[1],
            serde_json::json!({
                "a, b": "2026-01-15T09:30:00.000000+00:00",
                "c\"d": "2026-01-15T09:30:00.000000"
            })
        );
        assert_eq!(
            row[2],
            serde_json::json!([[
                "2026-01-15T09:30:00.000000",
                "2026-01-15T09:30:00.000000+00:00"
            ]])
        );
        assert_eq!(row[3], Value::from("infinity"));
        assert_eq!(row[4], Value::from("-infinity"));
        assert_eq!(row[5], Value::from("500000-01-01"));
        assert_eq!(row[6], Value::from("infinity"));
        assert_eq!(row[7], Value::from("-infinity"));
        assert_eq!(row[8], Value::from("24:00:00.000000"));

        // Pre-1970 nanosecond timestamp floors to previous microsecond rather than 1970-01-01.
        assert_eq!(
            timestamp(TimeUnit::Nanosecond, -500, false),
            Value::from("1969-12-31T23:59:59.999999")
        );
    }

    #[test]
    fn a_limit_truncates_and_says_so() {
        let options = QueryOptions {
            limit: Some(1),
            ..QueryOptions::default()
        };
        let result = query_bundle(&bundle(), "FROM concepts", options).unwrap();
        assert_eq!(result.rows.len(), 1);
        assert!(result.truncated);
    }

    #[test]
    fn the_query_sees_the_bundle_and_nothing_else() {
        for sql in [
            "SELECT * FROM read_csv('/etc/hosts')",
            "COPY (SELECT 1) TO '/tmp/okf-escape.csv'",
            "SET enable_external_access = true",
            "INSTALL httpfs",
        ] {
            assert!(
                matches!(run(sql), Err(QueryError::Query(_) | QueryError::NotAQuery)),
                "{sql} should be refused"
            );
        }
        assert!(!Path::new("/tmp/okf-escape.csv").exists());
    }

    #[test]
    fn only_one_query_runs() {
        assert!(matches!(
            run("SELECT 1; SELECT 2"),
            Err(QueryError::Query(_))
        ));
        assert!(matches!(
            run("CREATE TABLE t (x INT)"),
            Err(QueryError::NotAQuery)
        ));
        let typo = run("SELEC 1").unwrap_err().to_string();
        assert!(
            typo.contains("SELEC 1") && !typo.contains("DESCRIBE"),
            "{typo}"
        );
    }
}
