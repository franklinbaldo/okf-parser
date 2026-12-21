//! Declared foreign keys as reference nodes (RFC 0018), and projection
//! documents composed from them (RFC 0018 section 5).
//!
//! A reference never invents a relationship: every one follows a `FOREIGN
//! KEY` declared in `okf.schema.sql`. A projection names one root type and
//! the declared relations to traverse; it is a composed shape, never a
//! concept type of its own.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use super::contract::{
    Contract, Field, ForeignKeyMeta, Node, Reference, py_repr, unique_model_names,
};
use super::{RefsMode, SchemaError};
use crate::catalog::identifier_key;
use crate::relational::ForeignKeyConstraint;

/// The authored `type` of a projection document.
pub const PROJECTION_TYPE: &str = "Projection";

fn reference_error(message: String) -> SchemaError {
    SchemaError::Reference(message)
}

/// The contracts with every declared foreign key compiled to a reference. A
/// key whose type has no documents contributes nothing.
pub fn apply_references(
    contracts: &[Contract],
    foreign_keys: &[ForeignKeyConstraint],
    refs: RefsMode,
) -> Result<Vec<Contract>, SchemaError> {
    if refs == RefsMode::Embed {
        let composite: Vec<String> = foreign_keys
            .iter()
            .filter(|key| key.columns.len() > 1)
            .map(|key| format!("{}({})", key.table, key.columns.join(", ")))
            .collect();
        if !composite.is_empty() {
            return Err(reference_error(format!(
                "cannot embed a composite foreign key: {}. Embedding replaces the key's columns \
                 with one member, and only a projection can name it; export with --refs=key, or \
                 declare a projection member for it",
                composite.join(", ")
            )));
        }
    }
    let canonical_types: BTreeMap<String, &str> = contracts
        .iter()
        .map(|contract| {
            (
                identifier_key(&contract.concept_type),
                contract.concept_type.as_str(),
            )
        })
        .collect();
    let mut by_table: BTreeMap<String, Vec<&ForeignKeyConstraint>> = BTreeMap::new();
    let mut sorted: Vec<&ForeignKeyConstraint> = foreign_keys.iter().collect();
    sorted.sort_by(|a, b| (&a.table, &a.name).cmp(&(&b.table, &b.name)));
    for key in sorted {
        by_table
            .entry(identifier_key(&key.table))
            .or_default()
            .push(key);
    }
    contracts
        .iter()
        .map(
            |contract| match by_table.get(&identifier_key(&contract.concept_type)) {
                Some(keys) => referenced(contract, keys, refs, &canonical_types),
                None => Ok(contract.clone()),
            },
        )
        .collect()
}

fn referenced(
    contract: &Contract,
    foreign_keys: &[&ForeignKeyConstraint],
    refs: RefsMode,
    canonical_types: &BTreeMap<String, &str>,
) -> Result<Contract, SchemaError> {
    let mut positions: BTreeMap<String, (&ForeignKeyConstraint, usize)> = BTreeMap::new();
    for key in foreign_keys {
        for (position, column) in key.columns.iter().enumerate() {
            if positions
                .insert(identifier_key(column), (key, position))
                .is_some()
            {
                return Err(reference_error(format!(
                    "{}.{} participates in more than one declared foreign key; a column can carry \
                     only one reference",
                    key.table, column
                )));
            }
        }
    }
    let present: BTreeSet<String> = contract
        .fields
        .iter()
        .map(|f| identifier_key(&f.name))
        .collect();
    let missing: Vec<String> = positions
        .iter()
        .filter(|(column_key, _)| !present.contains(*column_key))
        .map(|(_, (key, pos))| format!("{}.{}", contract.concept_type, key.columns[*pos]))
        .collect();
    if !missing.is_empty() {
        return Err(reference_error(format!(
            "declared foreign key column is absent from every {} document: {}",
            contract.concept_type,
            missing.join(", ")
        )));
    }
    if refs == RefsMode::Embed {
        for key in foreign_keys {
            if !canonical_types.contains_key(&identifier_key(&key.referenced_table)) {
                return Err(reference_error(format!(
                    "cannot embed reference from `{}` to `{}`: target concept type has no contract",
                    contract.concept_type, key.referenced_table
                )));
            }
        }
    }
    let mut fields = Vec::with_capacity(contract.fields.len());
    for field in &contract.fields {
        let Some((key, position)) = positions.get(&identifier_key(&field.name)) else {
            fields.push(field.clone());
            continue;
        };
        let target_type = canonical_types
            .get(&identifier_key(&key.referenced_table))
            .copied()
            .unwrap_or(key.referenced_table.as_str())
            .to_owned();
        let meta = ForeignKeyMeta {
            concept_type: target_type,
            columns: key.columns.clone(),
            referenced_columns: key.referenced_columns.clone(),
        };
        fields.push(Field {
            value: Node::Ref(match refs {
                RefsMode::Embed => Reference::Embedded { meta },
                RefsMode::Key => Reference::Keyed {
                    meta,
                    position: *position,
                    value: Box::new(field.value.clone()),
                },
            }),
            ..field.clone()
        });
    }
    Ok(Contract {
        fields,
        ..contract.clone()
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RelationDirection {
    ToOne,
    ToMany,
}

/// One declared member of a projection, resolved to its foreign key.
#[derive(Debug, Clone)]
pub struct Member {
    alias: String,
    concept_type: String,
    columns: Vec<String>,
    referenced_columns: Vec<String>,
    direction: RelationDirection,
    optional: bool,
}

/// A composed shape: one root type plus its declared members.
#[derive(Debug, Clone)]
pub struct Projection {
    name: String,
    root: String,
    members: Vec<Member>,
}

fn projection_error(message: String) -> SchemaError {
    SchemaError::Projection(message)
}

fn text<'a>(
    document: &'a Map<String, Value>,
    key: &str,
    missing: String,
) -> Result<&'a str, SchemaError> {
    document
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| projection_error(missing))
}

/// A value as Python's `repr` spells the frontmatter view of it.
fn value_repr(value: &Value) -> String {
    match value {
        Value::String(text) => py_repr(text),
        Value::Null => "None".to_owned(),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(value_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(k, v)| format!("{}: {}", py_repr(k), value_repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        other => other.to_string(),
    }
}

fn member(
    entry: &Map<String, Value>,
    name: &str,
    root: &str,
    foreign_keys: &[ForeignKeyConstraint],
    types_by_key: &BTreeMap<String, &str>,
) -> Result<Member, SchemaError> {
    let unrecognized: Vec<&str> = entry
        .keys()
        .map(String::as_str)
        .filter(|key| !matches!(*key, "relation" | "as" | "optional" | "direction"))
        .collect();
    if !unrecognized.is_empty() {
        return Err(projection_error(format!(
            "projection {}: unrecognized member key(s) {}; a projection declares composition only",
            py_repr(name),
            unrecognized.join(", ")
        )));
    }
    let relation = text(
        entry,
        "relation",
        format!("projection {}: member has no relation", py_repr(name)),
    )?;
    let alias = text(
        entry,
        "as",
        format!(
            "projection {}: member {} has no 'as' name",
            py_repr(name),
            py_repr(relation)
        ),
    )?;
    let (from_type, column) = relation
        .split_once('.')
        .map(|(from, column)| (from.trim(), column.trim()))
        .filter(|(from, column)| !from.is_empty() && !column.is_empty())
        .ok_or_else(|| {
            projection_error(format!(
                "projection {}: relation {} must be written 'FromType.field', naming a declared \
                 foreign key",
                py_repr(name),
                py_repr(relation)
            ))
        })?;
    let from_key = identifier_key(from_type);
    let column_key = identifier_key(column);
    let matches: Vec<&ForeignKeyConstraint> = foreign_keys
        .iter()
        .filter(|key| {
            identifier_key(&key.table) == from_key
                && key.columns.iter().any(|c| identifier_key(c) == column_key)
        })
        .collect();
    let key = match matches.as_slice() {
        [] => {
            return Err(projection_error(format!(
                "projection {}: the relational contract does not declare a foreign key for {}; a \
                 projection cannot invent a relationship",
                py_repr(name),
                py_repr(relation)
            )));
        }
        [key] => *key,
        many => {
            let mut named: Vec<&str> = many.iter().map(|key| key.name.as_str()).collect();
            named.sort_unstable();
            return Err(projection_error(format!(
                "projection {}: {} is ambiguous, it participates in more than one declared \
                 foreign key ({})",
                py_repr(name),
                py_repr(relation),
                named.join(", ")
            )));
        }
    };
    let explicit_direction = match entry.get("direction") {
        None => None,
        Some(Value::String(value)) => match value.as_str() {
            "outgoing" | "to-one" | "to_one" => Some(RelationDirection::ToOne),
            "incoming" | "to-many" | "to_many" => Some(RelationDirection::ToMany),
            other => {
                return Err(projection_error(format!(
                    "projection {}: {} direction must be 'outgoing', 'incoming', 'to-one', or \
                     'to-many', got {}",
                    py_repr(name),
                    py_repr(relation),
                    py_repr(other)
                )));
            }
        },
        Some(other) => {
            return Err(projection_error(format!(
                "projection {}: {} direction must be a string, got {}",
                py_repr(name),
                py_repr(relation),
                value_repr(other)
            )));
        }
    };
    let root_key = identifier_key(root);
    let key_table_matches = identifier_key(&key.table) == root_key;
    let key_ref_matches = identifier_key(&key.referenced_table) == root_key;
    // RFC 0007 defaults N:1 by key ownership (a key on the root, including a
    // self-reference, is ToOne; a key pointing at the root is ToMany). An
    // explicit `direction` overrides that default for incoming self-references.
    let direction = match explicit_direction {
        Some(RelationDirection::ToOne) => {
            if !key_table_matches {
                return Err(projection_error(format!(
                    "projection {}: {} connects {} to {}, so direction cannot be outgoing from \
                     {root}",
                    py_repr(name),
                    py_repr(relation),
                    key.referenced_table,
                    key.table
                )));
            }
            RelationDirection::ToOne
        }
        Some(RelationDirection::ToMany) => {
            if !key_ref_matches {
                return Err(projection_error(format!(
                    "projection {}: {} connects {} to {}, so direction cannot be incoming to \
                     {root}",
                    py_repr(name),
                    py_repr(relation),
                    key.referenced_table,
                    key.table
                )));
            }
            RelationDirection::ToMany
        }
        None => {
            if key_table_matches {
                RelationDirection::ToOne
            } else if key_ref_matches {
                RelationDirection::ToMany
            } else {
                return Err(projection_error(format!(
                    "projection {}: {} connects {} to {}, not {root}",
                    py_repr(name),
                    py_repr(relation),
                    key.referenced_table,
                    key.table
                )));
            }
        }
    };
    let raw_target = match direction {
        RelationDirection::ToOne => key.referenced_table.as_str(),
        RelationDirection::ToMany => key.table.as_str(),
    };
    let canonical_target = types_by_key
        .get(&identifier_key(raw_target))
        .copied()
        .ok_or_else(|| {
            projection_error(format!(
                "projection {}: target concept type {} has no contract",
                py_repr(name),
                py_repr(raw_target)
            ))
        })?;
    let optional = match entry.get("optional") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(flag)) if flag == "true" => true,
        Some(Value::String(flag)) if flag == "false" => false,
        Some(other) => {
            return Err(projection_error(format!(
                "projection {}: {} optional must be a boolean, got {}",
                py_repr(name),
                py_repr(relation),
                value_repr(other)
            )));
        }
    };
    Ok(Member {
        alias: alias.to_owned(),
        concept_type: canonical_target.to_owned(),
        columns: key.columns.clone(),
        referenced_columns: key.referenced_columns.clone(),
        direction,
        optional,
    })
}

fn projection(
    document: &Map<String, Value>,
    foreign_keys: &[ForeignKeyConstraint],
    types_by_key: &BTreeMap<String, &str>,
) -> Result<Projection, SchemaError> {
    let name = text(
        document,
        "name",
        "projection document has no name".to_owned(),
    )?;
    if types_by_key.contains_key(&identifier_key(name)) {
        return Err(projection_error(format!(
            "projection name {0} collides with concept type {0}; a projection is not a concept type",
            py_repr(name)
        )));
    }
    let root = text(
        document,
        "root",
        format!("projection {} has no root", py_repr(name)),
    )?;
    let Some(&canonical_root) = types_by_key.get(&identifier_key(root)) else {
        return Err(projection_error(format!(
            "projection {}: root {} is an unknown concept type",
            py_repr(name),
            py_repr(root)
        )));
    };
    let entries: Vec<&Map<String, Value>> = match document.get("include") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_object().ok_or_else(|| {
                    projection_error(format!(
                        "projection {}: include member must be a mapping, got {}",
                        py_repr(name),
                        value_repr(item)
                    ))
                })
            })
            .collect::<Result<_, _>>()?,
        Some(_) => {
            return Err(projection_error(format!(
                "projection {}: include must be a list of members",
                py_repr(name)
            )));
        }
    };
    let members = entries
        .into_iter()
        .map(|entry| member(entry, name, canonical_root, foreign_keys, types_by_key))
        .collect::<Result<Vec<_>, _>>()?;
    let mut seen = BTreeSet::new();
    for member in &members {
        if !seen.insert(member.alias.as_str()) {
            return Err(projection_error(format!(
                "projection {} declares {} twice",
                py_repr(name),
                py_repr(&member.alias)
            )));
        }
    }
    Ok(Projection {
        name: name.to_owned(),
        root: canonical_root.to_owned(),
        members,
    })
}

/// Resolve projection documents against the declared foreign keys, by name.
pub fn parse_projections(
    documents: &[Map<String, Value>],
    foreign_keys: &[ForeignKeyConstraint],
    concept_types: &[&str],
) -> Result<Vec<Projection>, SchemaError> {
    let types_by_key: BTreeMap<String, &str> = concept_types
        .iter()
        .map(|&name| (identifier_key(name), name))
        .collect();
    let mut projections = documents
        .iter()
        .map(|document| projection(document, foreign_keys, &types_by_key))
        .collect::<Result<Vec<_>, _>>()?;
    projections.sort_by(|a, b| a.name.cmp(&b.name));
    for pair in projections.windows(2) {
        if pair[0].name == pair[1].name {
            return Err(projection_error(format!(
                "projection {} is declared twice",
                py_repr(&pair[0].name)
            )));
        }
    }
    Ok(projections)
}

/// Each projection as a contract: its root's fields, then one named
/// reference per member (a list for a collection).
pub fn compile_projections(
    projections: &[Projection],
    contracts: &[Contract],
) -> Result<Vec<Contract>, SchemaError> {
    let by_type: BTreeMap<String, &Contract> = contracts
        .iter()
        .map(|contract| (identifier_key(&contract.concept_type), contract))
        .collect();
    let names = unique_model_names(projections.iter().map(|p| p.name.as_str()), "Projection")?;
    let mut compiled = Vec::with_capacity(projections.len());
    for projection in projections {
        let root = by_type
            .get(&identifier_key(&projection.root))
            .ok_or_else(|| {
                projection_error(format!(
                    "projection {}: root contract {} was not compiled",
                    py_repr(&projection.name),
                    py_repr(&projection.root)
                ))
            })?;
        let mut fields = root.fields.clone();
        for member in &projection.members {
            let target = by_type
                .get(&identifier_key(&member.concept_type))
                .ok_or_else(|| {
                    projection_error(format!(
                        "projection {}: target concept type {} has no contract",
                        py_repr(&projection.name),
                        py_repr(&member.concept_type)
                    ))
                })?;
            if root
                .fields
                .iter()
                .any(|field| identifier_key(&field.name) == identifier_key(&member.alias))
            {
                return Err(projection_error(format!(
                    "projection {}: member {} collides with a field of the root contract",
                    py_repr(&projection.name),
                    py_repr(&member.alias)
                )));
            }
            let reference = Node::Ref(Reference::Embedded {
                meta: ForeignKeyMeta {
                    concept_type: target.concept_type.clone(),
                    columns: member.columns.clone(),
                    referenced_columns: member.referenced_columns.clone(),
                },
            });
            fields.push(Field {
                name: member.alias.clone(),
                required: true,
                nullable: member.optional,
                value: match member.direction {
                    RelationDirection::ToMany => Node::List {
                        item: Box::new(reference),
                        item_nullable: false,
                        declared_type: None,
                    },
                    RelationDirection::ToOne => reference,
                },
            });
        }
        compiled.push(Contract {
            concept_type: projection.name.clone(),
            model_name: names[&projection.name].clone(),
            fields,
        });
    }
    Ok(compiled)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::schema::contract::{CastKind, ScalarNode};

    fn order_contract() -> Contract {
        Contract {
            concept_type: "order".to_owned(),
            model_name: "Order".to_owned(),
            fields: vec![
                Field {
                    name: "type".to_owned(),
                    required: true,
                    nullable: false,
                    value: Node::Literal {
                        value: "order".to_owned(),
                    },
                },
                Field {
                    name: "customer_id".to_owned(),
                    required: true,
                    nullable: false,
                    value: Node::Scalar(ScalarNode::Inferred(CastKind::String)),
                },
            ],
        }
    }

    #[test]
    fn duplicate_foreign_key_column_is_rejected() {
        let contracts = [order_contract()];
        let fks = vec![
            ForeignKeyConstraint {
                table: "order".to_owned(),
                columns: vec!["customer_id".to_owned()],
                referenced_table: "customer".to_owned(),
                referenced_columns: vec!["id".to_owned()],
                name: "fk_customer".to_owned(),
            },
            ForeignKeyConstraint {
                table: "order".to_owned(),
                columns: vec!["customer_id".to_owned()],
                referenced_table: "account".to_owned(),
                referenced_columns: vec!["id".to_owned()],
                name: "fk_account".to_owned(),
            },
        ];

        let err = apply_references(&contracts, &fks, RefsMode::Key)
            .expect_err("column in two FKs must be rejected");
        assert!(
            matches!(err, SchemaError::Reference(ref msg) if msg.contains("more than one declared foreign key")),
            "unexpected error: {err:?}"
        );
    }

    #[test]
    fn embed_rejects_missing_target_and_resolves_case_insensitively() {
        let contracts = [order_contract()];
        let missing_fks = vec![ForeignKeyConstraint {
            table: "Order".to_owned(),
            columns: vec!["CUSTOMER_ID".to_owned()],
            referenced_table: "customer".to_owned(),
            referenced_columns: vec!["id".to_owned()],
            name: "fk_customer".to_owned(),
        }];
        let err = apply_references(&contracts, &missing_fks, RefsMode::Embed).unwrap_err();
        assert!(
            matches!(err, SchemaError::Reference(ref msg) if msg.contains("customer")),
            "{err:?}"
        );

        let customer = Contract {
            concept_type: "Customer".to_owned(),
            model_name: "Customer".to_owned(),
            fields: vec![Field {
                name: "id".to_owned(),
                required: true,
                nullable: false,
                value: Node::Scalar(ScalarNode::Inferred(CastKind::String)),
            }],
        };
        let embedded =
            apply_references(&[order_contract(), customer], &missing_fks, RefsMode::Embed).unwrap();
        match &embedded[0].fields[1].value {
            Node::Ref(Reference::Embedded { meta }) => assert_eq!(meta.concept_type, "Customer"),
            other => panic!("expected embedded ref, got {other:?}"),
        }

        let docs = vec![
            json!({
                "name": "order_view",
                "root": "ORDER",
                "include": [{ "relation": "order.customer_id", "as": "customer" }]
            })
            .as_object()
            .unwrap()
            .clone(),
        ];
        let err = parse_projections(&docs, &missing_fks, &["order"]).unwrap_err();
        assert!(
            matches!(err, SchemaError::Projection(ref msg) if msg.contains("customer")),
            "{err:?}"
        );
    }

    #[test]
    fn self_reference_supports_explicit_incoming_collection_direction() {
        let node_contract = Contract {
            concept_type: "node".to_owned(),
            model_name: "Node".to_owned(),
            fields: vec![
                Field {
                    name: "type".to_owned(),
                    required: true,
                    nullable: false,
                    value: Node::Literal {
                        value: "node".to_owned(),
                    },
                },
                Field {
                    name: "id".to_owned(),
                    required: true,
                    nullable: false,
                    value: Node::Scalar(ScalarNode::Inferred(CastKind::String)),
                },
                Field {
                    name: "parent_id".to_owned(),
                    required: false,
                    nullable: true,
                    value: Node::Scalar(ScalarNode::Inferred(CastKind::String)),
                },
            ],
        };
        let fks = vec![ForeignKeyConstraint {
            table: "node".to_owned(),
            columns: vec!["parent_id".to_owned()],
            referenced_table: "node".to_owned(),
            referenced_columns: vec!["id".to_owned()],
            name: "fk_node_parent".to_owned(),
        }];
        let docs = vec![
            json!({
                "name": "node_with_parent",
                "root": "node",
                "include": [
                    { "relation": "node.parent_id", "as": "parent" }
                ]
            })
            .as_object()
            .unwrap()
            .clone(),
            json!({
                "name": "node_with_children",
                "root": "node",
                "include": [
                    { "relation": "node.parent_id", "as": "children", "direction": "incoming" }
                ]
            })
            .as_object()
            .unwrap()
            .clone(),
        ];

        let projections = parse_projections(&docs, &fks, &["node"]).expect("valid projections");
        let compiled =
            compile_projections(&projections, &[node_contract]).expect("compile projections");

        let with_parent = compiled
            .iter()
            .find(|c| c.concept_type == "node_with_parent")
            .expect("node_with_parent projection");
        let parent_field = with_parent
            .fields
            .iter()
            .find(|f| f.name == "parent")
            .expect("parent field");
        assert!(matches!(
            parent_field.value,
            Node::Ref(Reference::Embedded { .. })
        ));

        let with_children = compiled
            .iter()
            .find(|c| c.concept_type == "node_with_children")
            .expect("node_with_children projection");
        let children_field = with_children
            .fields
            .iter()
            .find(|f| f.name == "children")
            .expect("children field");
        match &children_field.value {
            Node::List { item, .. } => assert!(matches!(
                item.as_ref(),
                Node::Ref(Reference::Embedded { meta }) if meta.concept_type == "node"
            )),
            other => panic!("expected List of embedded Ref for incoming direction, got {other:?}"),
        }
    }
}
