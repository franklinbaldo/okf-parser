//! Types and identifiers as DuckDB's catalog spells them.
//!
//! DuckDB stays the parser and normalizer: a declared column's type is read
//! back from `duckdb_columns()` and only classified here, never re-derived.

use serde::Serialize;

/// The coarse family of a catalog type, enough to choose a raw carrier and
/// an export shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TypeFamily {
    String,
    Boolean,
    Integer,
    Float,
    Decimal,
    Date,
    Timestamp,
    Timestamptz,
    Uuid,
    List,
    Unsupported,
}

/// Paired decimal precision and scale reported by DuckDB or parsed from type SQL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DecimalParams {
    pub precision: u32,
    pub scale: u32,
}

/// How an authored value is carried into DuckDB before casting into its declared column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawCarrier {
    ScalarText,
    FlatListJson,
    StructuredJson,
}

/// Whether a catalog entry in `information_schema.tables` is a base table or a view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaRelationKind {
    Table,
    View,
}

/// One table or view present inside a [`Schema`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaRelation {
    pub name: String,
    pub kind: SchemaRelationKind,
}

/// A scalar catalog type with typed integer width/signedness and decimal
/// parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarType {
    String,
    Boolean,
    Integer { signed: bool, bits: u8 },
    Float,
    Decimal(Option<DecimalParams>),
    Date,
    Timestamp,
    Timestamptz,
    Uuid,
    Unsupported,
}

impl ScalarType {
    pub const fn family(self) -> TypeFamily {
        match self {
            Self::String => TypeFamily::String,
            Self::Boolean => TypeFamily::Boolean,
            Self::Integer { .. } => TypeFamily::Integer,
            Self::Float => TypeFamily::Float,
            Self::Decimal(_) => TypeFamily::Decimal,
            Self::Date => TypeFamily::Date,
            Self::Timestamp => TypeFamily::Timestamp,
            Self::Timestamptz => TypeFamily::Timestamptz,
            Self::Uuid => TypeFamily::Uuid,
            Self::Unsupported => TypeFamily::Unsupported,
        }
    }
}

/// Structural kind of a catalog type: either a scalar or a list wrapping a
/// concrete element type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogicalKind {
    Scalar(ScalarType),
    List(Box<LogicalType>),
}

/// One catalog type, keeping its exact SQL spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogicalType {
    pub sql: String,
    pub kind: LogicalKind,
}

impl Serialize for LogicalType {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct WireLogicalType<'a> {
            sql: &'a str,
            family: TypeFamily,
            #[serde(skip_serializing_if = "Option::is_none")]
            precision: Option<u32>,
            #[serde(skip_serializing_if = "Option::is_none")]
            scale: Option<u32>,
            #[serde(skip_serializing_if = "Option::is_none")]
            element: Option<&'a LogicalType>,
        }

        WireLogicalType {
            sql: &self.sql,
            family: self.family(),
            precision: self.precision(),
            scale: self.scale(),
            element: self.element(),
        }
        .serialize(serializer)
    }
}

fn scalar_type(key: &str) -> ScalarType {
    match key {
        "VARCHAR" => ScalarType::String,
        "BOOLEAN" => ScalarType::Boolean,
        "TINYINT" => ScalarType::Integer {
            signed: true,
            bits: 8,
        },
        "SMALLINT" => ScalarType::Integer {
            signed: true,
            bits: 16,
        },
        "INTEGER" => ScalarType::Integer {
            signed: true,
            bits: 32,
        },
        "BIGINT" => ScalarType::Integer {
            signed: true,
            bits: 64,
        },
        "HUGEINT" => ScalarType::Integer {
            signed: true,
            bits: 128,
        },
        "UTINYINT" => ScalarType::Integer {
            signed: false,
            bits: 8,
        },
        "USMALLINT" => ScalarType::Integer {
            signed: false,
            bits: 16,
        },
        "UINTEGER" => ScalarType::Integer {
            signed: false,
            bits: 32,
        },
        "UBIGINT" => ScalarType::Integer {
            signed: false,
            bits: 64,
        },
        "UHUGEINT" => ScalarType::Integer {
            signed: false,
            bits: 128,
        },
        "FLOAT" | "REAL" | "DOUBLE" => ScalarType::Float,
        "DATE" => ScalarType::Date,
        "TIMESTAMP" | "TIMESTAMP_S" | "TIMESTAMP_MS" | "TIMESTAMP_NS" => ScalarType::Timestamp,
        "TIMESTAMPTZ" | "TIMESTAMP WITH TIME ZONE" => ScalarType::Timestamptz,
        "UUID" => ScalarType::Uuid,
        _ => ScalarType::Unsupported,
    }
}

/// `DECIMAL(p,s)` or `DECIMAL(p)` spelled out in a type name.
fn decimal_parameters(key: &str) -> Option<DecimalParams> {
    let rest = key.strip_prefix("DECIMAL")?;
    let inner = rest
        .trim_start()
        .strip_prefix('(')
        .and_then(|rest| rest.strip_suffix(')'))?;
    if let Some((precision, scale)) = inner.split_once(',') {
        match (precision.trim().parse().ok(), scale.trim().parse().ok()) {
            (Some(precision), Some(scale)) => Some(DecimalParams { precision, scale }),
            _ => None,
        }
    } else if let Ok(precision) = inner.trim().parse() {
        Some(DecimalParams {
            precision,
            scale: 0,
        })
    } else {
        None
    }
}

fn is_decimal_spelling(key: &str) -> bool {
    key.strip_prefix("DECIMAL")
        .map(str::trim_start)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('('))
}

impl LogicalType {
    /// Classify a normalized catalog type; the catalog's own precision and
    /// scale win as a unit over the ones spelled in the name.
    pub fn from_catalog(data_type: &str, precision: Option<u32>, scale: Option<u32>) -> Self {
        let sql = data_type.split_whitespace().collect::<Vec<_>>().join(" ");
        let key = sql.to_uppercase();
        if let Some(element) = sql.strip_suffix("[]") {
            let kind = LogicalKind::List(Box::new(Self::from_catalog(element, None, None)));
            return Self { sql, kind };
        }
        if is_decimal_spelling(&key) {
            let params = match (precision, scale) {
                (Some(precision), Some(scale)) => Some(DecimalParams { precision, scale }),
                _ => decimal_parameters(&key),
            };
            return Self {
                sql,
                kind: LogicalKind::Scalar(ScalarType::Decimal(params)),
            };
        }
        Self {
            sql,
            kind: LogicalKind::Scalar(scalar_type(&key)),
        }
    }

    pub fn family(&self) -> TypeFamily {
        match &self.kind {
            LogicalKind::Scalar(scalar) => scalar.family(),
            LogicalKind::List(_) => TypeFamily::List,
        }
    }

    pub fn precision(&self) -> Option<u32> {
        match &self.kind {
            LogicalKind::Scalar(ScalarType::Decimal(Some(params))) => Some(params.precision),
            _ => None,
        }
    }

    pub fn scale(&self) -> Option<u32> {
        match &self.kind {
            LogicalKind::Scalar(ScalarType::Decimal(Some(params))) => Some(params.scale),
            _ => None,
        }
    }

    pub fn element(&self) -> Option<&Self> {
        match &self.kind {
            LogicalKind::List(element) => Some(element),
            LogicalKind::Scalar(_) => None,
        }
    }

    pub const fn is_list(&self) -> bool {
        matches!(self.kind, LogicalKind::List(_))
    }

    /// Whether this type is a single-level list whose element is a scalar type.
    pub fn is_flat_list(&self) -> bool {
        matches!(&self.kind, LogicalKind::List(inner) if matches!(inner.kind, LogicalKind::Scalar(_)))
    }

    /// How authored frontmatter values are serialized into this type's raw carrier column.
    pub fn raw_carrier(&self) -> RawCarrier {
        match &self.kind {
            LogicalKind::List(inner) if matches!(inner.kind, LogicalKind::Scalar(scalar) if !matches!(scalar, ScalarType::Unsupported)) => {
                RawCarrier::FlatListJson
            }
            LogicalKind::List(_) => RawCarrier::StructuredJson,
            LogicalKind::Scalar(ScalarType::Unsupported) => {
                let upper = self.sql.to_ascii_uppercase();
                if upper == "JSON"
                    || upper.starts_with("STRUCT(")
                    || upper.starts_with("MAP(")
                    || upper.starts_with("UNION(")
                    || upper.ends_with(']')
                {
                    RawCarrier::StructuredJson
                } else {
                    RawCarrier::ScalarText
                }
            }
            LogicalKind::Scalar(_) => RawCarrier::ScalarText,
        }
    }

    /// The raw column that carries authored text losslessly beside this type.
    pub fn raw_sql_type(&self) -> &'static str {
        match self.raw_carrier() {
            RawCarrier::FlatListJson => "VARCHAR[]",
            RawCarrier::ScalarText | RawCarrier::StructuredJson => "VARCHAR",
        }
    }
}

/// A schema inside one attached database. Names are always qualified with
/// the database too: a file `okf.duckdb` is the catalog `okf`, and a bare
/// `okf.concepts` would be ambiguous against the schema `okf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Schema {
    pub catalog: String,
    pub name: String,
}

impl Schema {
    /// `name` in the connection's current database.
    pub fn current(connection: &duckdb::Connection, name: &str) -> duckdb::Result<Self> {
        Ok(Self {
            catalog: connection.query_row("SELECT current_database()", [], |row| row.get(0))?,
            name: name.to_owned(),
        })
    }

    /// A sibling schema in the same database.
    pub fn sibling(&self, name: &str) -> Self {
        Self {
            catalog: self.catalog.clone(),
            name: name.to_owned(),
        }
    }

    /// The schema as SQL: `"catalog"."schema"`.
    pub fn sql(&self) -> String {
        format!("{}.{}", quote_ident(&self.catalog), quote_ident(&self.name))
    }

    /// One of its tables as SQL.
    pub fn table(&self, table: &str) -> String {
        format!("{}.{}", self.sql(), quote_ident(table))
    }

    /// Tables and views in this schema, matched ASCII case-insensitively.
    pub fn relations(
        &self,
        connection: &duckdb::Connection,
    ) -> duckdb::Result<Vec<SchemaRelation>> {
        let mut statement = connection.prepare(
            "SELECT table_name, table_type FROM information_schema.tables \
             WHERE lower(table_catalog) = lower(?) AND lower(table_schema) = lower(?) \
             ORDER BY table_name",
        )?;
        statement
            .query_map([&self.catalog, &self.name], |row| {
                let name: String = row.get(0)?;
                let table_type: String = row.get(1)?;
                let kind = if table_type.eq_ignore_ascii_case("VIEW") {
                    SchemaRelationKind::View
                } else {
                    SchemaRelationKind::Table
                };
                Ok(SchemaRelation { name, kind })
            })?
            .collect()
    }

    /// The names of its tables and views, sorted.
    pub fn tables(&self, connection: &duckdb::Connection) -> duckdb::Result<Vec<String>> {
        Ok(self
            .relations(connection)?
            .into_iter()
            .map(|relation| relation.name)
            .collect())
    }
}

/// Fold ASCII letters the way DuckDB resolves quoted identifiers.
pub fn identifier_key(identifier: &str) -> String {
    identifier.to_ascii_lowercase()
}

/// `identifier` as a quoted SQL identifier.
pub fn quote_ident(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

/// `value` as a SQL string literal.
pub fn quote_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimals_keep_their_parameters_and_unknown_types_their_spelling() {
        let decimal = LogicalType::from_catalog("DECIMAL(18,3)", None, None);
        assert_eq!(
            (decimal.family(), decimal.precision(), decimal.scale()),
            (TypeFamily::Decimal, Some(18), Some(3))
        );
        let catalog = LogicalType::from_catalog("DECIMAL(18,3)", Some(9), Some(2));
        assert_eq!((catalog.precision(), catalog.scale()), (Some(9), Some(2)));
        let partial_catalog = LogicalType::from_catalog("DECIMAL(18,3)", Some(9), None);
        assert_eq!(
            (partial_catalog.precision(), partial_catalog.scale()),
            (Some(18), Some(3))
        );
        let bare = LogicalType::from_catalog("DECIMAL", Some(18), Some(3));
        assert_eq!(
            (bare.family(), bare.precision(), bare.scale()),
            (TypeFamily::Decimal, Some(18), Some(3))
        );
        let bare_no_params = LogicalType::from_catalog("DECIMAL", None, None);
        assert_eq!(
            (
                bare_no_params.family(),
                bare_no_params.precision(),
                bare_no_params.scale()
            ),
            (TypeFamily::Decimal, None, None)
        );
        let odd = LogicalType::from_catalog("STRUCT(a  INTEGER)", None, None);
        assert_eq!(
            (odd.sql.as_str(), odd.family(), odd.raw_carrier()),
            (
                "STRUCT(a INTEGER)",
                TypeFamily::Unsupported,
                RawCarrier::StructuredJson
            )
        );
        assert_eq!(
            LogicalType::from_catalog("JSON", None, None).raw_carrier(),
            RawCarrier::StructuredJson
        );
        assert_eq!(
            LogicalType::from_catalog("TIME", None, None).raw_carrier(),
            RawCarrier::ScalarText
        );
        assert_eq!(
            LogicalType::from_catalog("INTEGER[2]", None, None).raw_carrier(),
            RawCarrier::StructuredJson
        );
    }

    #[test]
    fn lists_recurse_and_distinguish_flat_from_nested_carriers() {
        let flat = LogicalType::from_catalog("DATE[]", None, None);
        assert!(flat.is_flat_list());
        assert_eq!(flat.raw_carrier(), RawCarrier::FlatListJson);
        assert_eq!(flat.raw_sql_type(), "VARCHAR[]");

        let json_list = LogicalType::from_catalog("JSON[]", None, None);
        assert!(json_list.is_flat_list());
        assert_eq!(json_list.raw_carrier(), RawCarrier::StructuredJson);
        assert_eq!(json_list.raw_sql_type(), "VARCHAR");

        let list = LogicalType::from_catalog("DATE[][]", None, None);
        assert_eq!(list.family(), TypeFamily::List);
        assert!(!list.is_flat_list());
        assert_eq!(list.raw_carrier(), RawCarrier::StructuredJson);
        assert_eq!(list.raw_sql_type(), "VARCHAR");
        let inner = list.element().unwrap();
        assert_eq!(inner.family(), TypeFamily::List);
        assert_eq!(inner.element().unwrap().family(), TypeFamily::Date);
        assert_eq!(
            LogicalType::from_catalog("timestamp with time zone", None, None).family(),
            TypeFamily::Timestamptz
        );
        let json = serde_json::to_value(&list).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "sql": "DATE[][]",
                "family": "list",
                "element": {
                    "sql": "DATE[]",
                    "family": "list",
                    "element": {
                        "sql": "DATE",
                        "family": "date"
                    }
                }
            })
        );
    }

    #[test]
    fn quoting_doubles_the_delimiter() {
        assert_eq!(quote_ident("a\"b"), "\"a\"\"b\"");
        assert_eq!(quote_literal("it's"), "'it''s'");
        assert_eq!(identifier_key("Ação_X"), "ação_x");
    }
}
