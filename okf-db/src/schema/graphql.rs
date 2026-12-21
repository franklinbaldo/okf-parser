//! Contracts as read-only GraphQL SDL.
//!
//! Every concept type implements the generic `Concept` interface; its own
//! scalar fields follow, renamed to GraphQL names where they must be (the
//! original name is kept in `@okfField`). The Python shell builds the
//! executable schema from this SDL and the returned name mapping.

use std::collections::BTreeMap;

use serde::Serialize;
use unicode_normalization::UnicodeNormalization;

use super::SchemaError;
use super::contract::{CastKind, Contract, DeclaredScalar, Field, Node, Reference, ScalarNode};
use crate::catalog::ScalarType;

const BUILTIN_TYPE_NAMES: [&str; 15] = [
    "Query",
    "Concept",
    "Link",
    "Diagnostic",
    "JSON",
    "BigInt",
    "Decimal",
    "Date",
    "DateTime",
    "UUID",
    "String",
    "Int",
    "Float",
    "Boolean",
    "ID",
];

enum TypeOwner<'a> {
    Builtin,
    Concept(&'a str),
}

const GENERIC_FIELDS: [&str; 13] = [
    "id",
    "logicalKey",
    "path",
    "type",
    "title",
    "description",
    "sourceDigest",
    "parsedDigest",
    "body",
    "frontmatter",
    "links",
    "reverseLinks",
    "diagnostics",
];

const GENERIC_LINES: [&str; 13] = [
    "  id: ID!",
    "  logicalKey: String",
    "  path: String!",
    "  type: String!",
    "  title: String",
    "  description: String",
    "  sourceDigest: String!",
    "  parsedDigest: String!",
    "  body: String!",
    "  frontmatter: JSON!",
    "  links: [Link!]!",
    "  reverseLinks: [Link!]!",
    "  diagnostics: [Diagnostic!]!",
];

/// One concept type's GraphQL names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GraphqlType {
    pub name: String,
    /// Each GraphQL field name and the authored field it reads.
    pub fields: BTreeMap<String, String>,
}

/// The SDL and, per concept type, the names it uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GraphqlSdl {
    pub sdl: String,
    pub types: BTreeMap<String, GraphqlType>,
}

fn ascii_identifier(value: &str, prefix: &str) -> String {
    let ascii: String = value.nfkd().filter(char::is_ascii).collect();
    let mut identifier = String::with_capacity(ascii.len());
    for c in ascii.chars() {
        let c = if c == '_' || c.is_ascii_alphanumeric() {
            c
        } else {
            '_'
        };
        if !(c == '_' && identifier.ends_with('_')) {
            identifier.push(c);
        }
    }
    let mut identifier = identifier.trim_matches('_').to_owned();
    if identifier.is_empty() {
        identifier = prefix.to_owned();
    }
    if identifier.starts_with(|c: char| c.is_ascii_digit()) {
        identifier = format!("{prefix}_{identifier}");
    }
    identifier
}

fn field_name(name: &str) -> String {
    let plain = name
        .chars()
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric());
    if plain && !GENERIC_FIELDS.contains(&name) && !name.starts_with("__") {
        name.to_owned()
    } else {
        format!("field_{}", ascii_identifier(name, "value"))
    }
}

fn declared_scalar(declared: &DeclaredScalar) -> &'static str {
    match &declared.scalar {
        ScalarType::Integer { signed, bits } => {
            let small = if *signed { *bits <= 32 } else { *bits < 32 };
            if small { "Int" } else { "BigInt" }
        }
        ScalarType::String => "String",
        ScalarType::Boolean => "Boolean",
        ScalarType::Float => "Float",
        ScalarType::Decimal(_) => "Decimal",
        ScalarType::Date => "Date",
        ScalarType::Timestamp | ScalarType::Timestamptz => "DateTime",
        ScalarType::Uuid => "UUID",
        ScalarType::Unsupported => "JSON",
    }
}

fn node_type(node: &Node, type_names: &BTreeMap<&str, String>) -> Result<String, SchemaError> {
    Ok(match node {
        Node::Scalar(scalar) => match scalar {
            ScalarNode::Declared(declared) => declared_scalar(declared),
            ScalarNode::Inferred(kind) => match kind {
                CastKind::String => "String",
                CastKind::Boolean => "Boolean",
                CastKind::Integer => "BigInt",
                CastKind::Number => "Float",
                CastKind::Date => "Date",
                CastKind::Datetime => "DateTime",
            },
        }
        .to_owned(),
        Node::Literal { .. } => "String".to_owned(),
        Node::List {
            item,
            item_nullable,
            ..
        } => {
            let mut item = node_type(item, type_names)?;
            if !item_nullable {
                item.push('!');
            }
            format!("[{item}]")
        }
        Node::Ref(reference) => match reference {
            Reference::Keyed { value, .. } => node_type(value, type_names)?,
            Reference::Embedded { meta } => type_names
                .get(meta.concept_type.as_str())
                .cloned()
                .ok_or_else(|| {
                    SchemaError::Reference(format!(
                        "embedded reference targets unknown concept type {}",
                        super::py_repr(&meta.concept_type)
                    ))
                })?,
        },
        Node::Any | Node::Object { .. } => "JSON".to_owned(),
    })
}

fn field_type(field: &Field, type_names: &BTreeMap<&str, String>) -> Result<String, SchemaError> {
    let rendered = node_type(&field.value, type_names)?;
    Ok(if field.required && !field.nullable {
        format!("{rendered}!")
    } else {
        rendered
    })
}

fn literal(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// Every contract as a GraphQL object type implementing `Concept`.
pub fn render_graphql(contracts: &[Contract]) -> Result<GraphqlSdl, SchemaError> {
    let collision = SchemaError::GraphqlNameCollision;
    let mut types: BTreeMap<String, GraphqlType> = BTreeMap::new();
    let mut type_owners: BTreeMap<String, TypeOwner<'_>> = BUILTIN_TYPE_NAMES
        .iter()
        .map(|&name| (name.to_owned(), TypeOwner::Builtin))
        .collect();
    let mut type_names: BTreeMap<&str, String> = BTreeMap::new();
    for contract in contracts {
        let type_name = ascii_identifier(&contract.model_name, "Concept");
        match type_owners.get(&type_name) {
            Some(TypeOwner::Builtin) => {
                return Err(collision(format!(
                    "concept type {} maps to reserved GraphQL type {}",
                    super::py_repr(&contract.concept_type),
                    super::py_repr(&type_name)
                )));
            }
            Some(TypeOwner::Concept(previous)) => {
                if *previous == contract.concept_type {
                    return Err(collision(format!(
                        "duplicate contract for concept type {} (GraphQL type {})",
                        super::py_repr(&contract.concept_type),
                        super::py_repr(&type_name)
                    )));
                }
                return Err(collision(format!(
                    "concept types {} and {} both map to GraphQL type {}",
                    super::py_repr(previous),
                    super::py_repr(&contract.concept_type),
                    super::py_repr(&type_name)
                )));
            }
            None => {}
        }
        type_owners.insert(
            type_name.clone(),
            TypeOwner::Concept(&contract.concept_type),
        );
        type_names.insert(contract.concept_type.as_str(), type_name);
    }
    let mut lines: Vec<String> = [
        "scalar JSON",
        "scalar BigInt",
        "scalar Decimal",
        "scalar Date",
        "scalar DateTime",
        "scalar UUID",
        "",
        "directive @okfType(name: String!) on OBJECT",
        "directive @okfField(name: String!) on FIELD_DEFINITION",
        "",
        "type Link {",
        "  sourceId: ID!",
        "  rawTarget: String!",
        "  targetId: ID",
        "  exists: Boolean!",
        "  origin: String!",
        "}",
        "",
        "type Diagnostic {",
        "  code: String!",
        "  severity: String!",
        "  path: String!",
        "  message: String!",
        "}",
        "",
        "interface Concept {",
    ]
    .map(str::to_owned)
    .to_vec();
    lines.extend(GENERIC_LINES.map(str::to_owned));
    lines.extend(["}".to_owned(), String::new()]);

    for contract in contracts {
        let type_name = type_names[contract.concept_type.as_str()].clone();
        lines.push(format!(
            "type {type_name} implements Concept @okfType(name: {}) {{",
            literal(&contract.concept_type)
        ));
        lines.extend(GENERIC_LINES.map(str::to_owned));
        let mut fields: BTreeMap<String, String> = BTreeMap::new();
        for field in &contract.fields {
            if matches!(field.name.as_str(), "type" | "title" | "description") {
                continue;
            }
            let name = field_name(&field.name);
            if let Some(previous) = fields.get(&name)
                && *previous != field.name
            {
                return Err(collision(format!(
                    "fields {0}.{previous} and {0}.{1} both map to GraphQL field {type_name}.{name}",
                    contract.concept_type, field.name
                )));
            }
            let rendered = field_type(field, &type_names)?;
            if name == field.name {
                lines.push(format!("  {name}: {rendered}"));
            } else {
                lines.push(format!(
                    "  {name}: {rendered} @okfField(name: {})",
                    literal(&field.name)
                ));
            }
            fields.insert(name, field.name.clone());
        }
        lines.extend(["}".to_owned(), String::new()]);
        types.insert(
            contract.concept_type.clone(),
            GraphqlType {
                name: type_name,
                fields,
            },
        );
    }
    lines.extend(
        [
            "type Query {",
            "  concept(id: ID!): Concept",
            "  concepts(type: String, first: Int = 50, offset: Int = 0): [Concept!]!",
            "}",
        ]
        .map(str::to_owned),
    );
    let mut sdl = lines.join("\n");
    sdl.push('\n');
    Ok(GraphqlSdl { sdl, types })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::contract::{ForeignKeyMeta, ScalarNode};

    #[test]
    fn embedded_references_render_target_graphql_types_not_dummy_string() {
        let author = Contract {
            concept_type: "author".to_owned(),
            model_name: "Author".to_owned(),
            fields: vec![Field {
                name: "name".to_owned(),
                required: true,
                nullable: false,
                value: Node::Scalar(ScalarNode::Inferred(CastKind::String)),
            }],
        };
        let publicacao = Contract {
            concept_type: "publicacao".to_owned(),
            model_name: "Publicacao".to_owned(),
            fields: vec![Field {
                name: "numero".to_owned(),
                required: true,
                nullable: false,
                value: Node::Scalar(ScalarNode::Inferred(CastKind::String)),
            }],
        };
        let book = Contract {
            concept_type: "book".to_owned(),
            model_name: "Book".to_owned(),
            fields: vec![
                Field {
                    name: "author".to_owned(),
                    required: true,
                    nullable: false,
                    value: Node::Ref(Reference::Embedded {
                        meta: ForeignKeyMeta {
                            concept_type: "author".to_owned(),
                            columns: vec!["author".to_owned()],
                            referenced_columns: vec!["id".to_owned()],
                        },
                    }),
                },
                Field {
                    name: "publicacoes".to_owned(),
                    required: true,
                    nullable: false,
                    value: Node::List {
                        item: Box::new(Node::Ref(Reference::Embedded {
                            meta: ForeignKeyMeta {
                                concept_type: "publicacao".to_owned(),
                                columns: vec!["book_id".to_owned()],
                                referenced_columns: vec!["id".to_owned()],
                            },
                        })),
                        item_nullable: false,
                        declared_type: None,
                    },
                },
            ],
        };

        let rendered = render_graphql(&[author, book, publicacao]).expect("render graphql");
        assert!(
            rendered.sdl.contains("  author: Author!"),
            "expected Author!, got:\n{}",
            rendered.sdl
        );
        assert!(
            rendered.sdl.contains("  publicacoes: [Publicacao!]!"),
            "expected [Publicacao!]!, got:\n{}",
            rendered.sdl
        );
        assert!(!rendered.sdl.contains("author: String"));
        assert!(!rendered.sdl.contains("publicacoes: [String"));
    }

    #[test]
    fn embedded_reference_to_missing_contract_is_rejected() {
        let broken = Contract {
            concept_type: "book".to_owned(),
            model_name: "Book".to_owned(),
            fields: vec![Field {
                name: "author".to_owned(),
                required: true,
                nullable: false,
                value: Node::Ref(Reference::Embedded {
                    meta: ForeignKeyMeta {
                        concept_type: "missing_author".to_owned(),
                        columns: vec!["author".to_owned()],
                        referenced_columns: vec!["id".to_owned()],
                    },
                }),
            }],
        };

        let err = render_graphql(&[broken]).expect_err("missing target must fail");
        assert!(
            matches!(err, SchemaError::Reference(ref msg) if msg.contains("missing_author")),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn builtin_and_duplicate_contract_collisions_are_rejected() {
        for reserved in ["Query", "Link", "Concept"] {
            let contract = Contract {
                concept_type: reserved.to_lowercase(),
                model_name: reserved.to_owned(),
                fields: Vec::new(),
            };
            let err = render_graphql(&[contract]).unwrap_err();
            assert!(
                matches!(err, SchemaError::GraphqlNameCollision(ref msg) if msg.contains("reserved")),
                "{reserved}: {err:?}"
            );
        }

        let dup = Contract {
            concept_type: "book".to_owned(),
            model_name: "Book".to_owned(),
            fields: Vec::new(),
        };
        let err = render_graphql(&[dup.clone(), dup]).unwrap_err();
        assert!(
            matches!(err, SchemaError::GraphqlNameCollision(ref msg) if msg.contains("duplicate contract")),
            "{err:?}"
        );
    }
}
