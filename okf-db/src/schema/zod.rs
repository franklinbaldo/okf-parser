//! Contracts as Zod declarations.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use super::SchemaError;
use super::contract::{
    CastKind, Contract, DeclaredScalar, Node, Reference, ScalarNode, py_repr, unique_model_names,
};
use crate::catalog::ScalarType;

/// Where `z` is imported from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ZodImport {
    #[default]
    Zod,
    /// Astro content collections re-export Zod.
    Astro,
}

/// A JSON string literal, which JavaScript reads the same way.
fn literal(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn declared_scalar(declared: &DeclaredScalar) -> &'static str {
    match &declared.scalar {
        ScalarType::Integer { bits, .. } => {
            if *bits <= 32 {
                "z.number().int()"
            } else {
                "z.union([z.number().int(), z.bigint()])"
            }
        }
        ScalarType::String => "z.string()",
        ScalarType::Boolean => "z.boolean()",
        ScalarType::Float => "z.number()",
        ScalarType::Decimal(_) | ScalarType::Timestamp => "z.string()",
        ScalarType::Date => "z.iso.date()",
        ScalarType::Timestamptz => "z.iso.datetime({ offset: true })",
        ScalarType::Uuid => "z.uuid()",
        ScalarType::Unsupported => "z.unknown()",
    }
}

const fn scalar(kind: CastKind) -> &'static str {
    match kind {
        CastKind::Boolean => "z.boolean()",
        CastKind::Integer => "z.number().int()",
        CastKind::Number => "z.number()",
        CastKind::Date => "z.iso.date()",
        CastKind::Datetime => "z.iso.datetime({ offset: true, local: true })",
        CastKind::String => "z.string()",
    }
}

struct Renderer<'a> {
    names: &'a BTreeMap<String, String>,
    lazy: &'a BTreeSet<String>,
}

impl Renderer<'_> {
    fn variable(&self, concept_type: &str) -> Result<&str, SchemaError> {
        self.names
            .get(concept_type)
            .map(String::as_str)
            .ok_or_else(|| {
                SchemaError::Reference(format!(
                    "embedded reference targets unknown concept type {}",
                    py_repr(concept_type)
                ))
            })
    }

    fn reference(&self, reference: &Reference, indent: &str) -> Result<String, SchemaError> {
        Ok(match reference {
            Reference::Embedded { meta } => {
                let name = self.variable(&meta.concept_type)?;
                if self.lazy.contains(&meta.concept_type) {
                    format!("z.lazy(() => {name})")
                } else {
                    name.to_owned()
                }
            }
            Reference::Keyed { value, .. } => format!(
                "{}.describe({})",
                self.node(value, indent)?,
                literal(&reference.description())
            ),
        })
    }

    fn node(&self, node: &Node, indent: &str) -> Result<String, SchemaError> {
        Ok(match node {
            Node::Ref(reference) => self.reference(reference, indent)?,
            Node::Scalar(scalar_node) => match scalar_node {
                ScalarNode::Declared(declared) => declared_scalar(declared),
                ScalarNode::Inferred(kind) => scalar(*kind),
            }
            .to_owned(),
            Node::Literal { value } => format!("z.literal({})", literal(value)),
            Node::Any => "z.unknown()".to_owned(),
            Node::List {
                item,
                item_nullable,
                ..
            } => {
                let mut item = self.node(item, indent)?;
                if *item_nullable {
                    item.push_str(".nullable()");
                }
                format!("z.array({item})")
            }
            Node::Object { fields } => {
                let child = format!("{indent}  ");
                let mut rows = Vec::with_capacity(fields.len());
                for field in fields {
                    let mut rendered = self.node(&field.value, &child)?;
                    if field.nullable {
                        rendered.push_str(".nullable()");
                    }
                    if !field.required {
                        rendered.push_str(".optional()");
                    }
                    rows.push(format!("{child}{}: {rendered}", literal(&field.name)));
                }
                format!("z.object({{\n{}\n{indent}}})", rows.join(",\n"))
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VisitState {
    Visiting,
    Emitted,
}

fn embedded_targets<'a>(node: &'a Node, out: &mut Vec<&'a str>) {
    match node {
        Node::Ref(Reference::Embedded { meta }) => out.push(&meta.concept_type),
        Node::Ref(Reference::Keyed { value, .. }) => embedded_targets(value, out),
        Node::List { item, .. } => embedded_targets(item, out),
        Node::Object { fields } => {
            for field in fields {
                embedded_targets(&field.value, out);
            }
        }
        Node::Scalar(_) | Node::Literal { .. } | Node::Any => {}
    }
}

/// Declarations ordered so each embedded target precedes its user; the
/// targets a cycle makes impossible to order are closed with `z.lazy`.
fn declaration_order(
    contracts: &[Contract],
) -> Result<(Vec<&Contract>, BTreeSet<String>), SchemaError> {
    let by_type: BTreeMap<&str, &Contract> = contracts
        .iter()
        .map(|contract| (contract.concept_type.as_str(), contract))
        .collect();
    let mut ordered = Vec::with_capacity(contracts.len());
    let mut states: BTreeMap<&str, VisitState> = BTreeMap::new();
    let mut lazy = BTreeSet::new();

    fn visit<'a>(
        concept_type: &'a str,
        by_type: &BTreeMap<&'a str, &'a Contract>,
        ordered: &mut Vec<&'a Contract>,
        states: &mut BTreeMap<&'a str, VisitState>,
        lazy: &mut BTreeSet<String>,
    ) -> Result<(), SchemaError> {
        let Some(contract) = by_type.get(concept_type) else {
            return Err(SchemaError::Reference(format!(
                "embedded reference targets unknown concept type {}",
                py_repr(concept_type)
            )));
        };
        match states.get(concept_type) {
            Some(VisitState::Emitted) => return Ok(()),
            Some(VisitState::Visiting) => {
                lazy.insert(concept_type.to_owned());
                return Ok(());
            }
            None => {}
        }
        states.insert(concept_type, VisitState::Visiting);
        let mut targets = Vec::new();
        for field in &contract.fields {
            embedded_targets(&field.value, &mut targets);
        }
        for target in targets {
            visit(target, by_type, ordered, states, lazy)?;
        }
        states.insert(concept_type, VisitState::Emitted);
        ordered.push(contract);
        Ok(())
    }

    for contract in contracts {
        visit(
            &contract.concept_type,
            &by_type,
            &mut ordered,
            &mut states,
            &mut lazy,
        )?;
    }
    Ok((ordered, lazy))
}

/// Every contract as an exported Zod schema.
pub fn render_zod(contracts: &[Contract], import: ZodImport) -> Result<String, SchemaError> {
    let names = unique_model_names(contracts.iter().map(|c| c.concept_type.as_str()), "Schema")?;
    let (ordered, lazy) = declaration_order(contracts)?;
    let renderer = Renderer {
        names: &names,
        lazy: &lazy,
    };
    let mut lines = vec![
        "// Generated by okf-parser".to_owned(),
        match import {
            ZodImport::Zod => "import { z } from 'zod';",
            ZodImport::Astro => "import { z } from 'astro:content';",
        }
        .to_owned(),
        String::new(),
    ];
    for contract in ordered {
        let root = Node::Object {
            fields: contract.fields.clone(),
        };
        lines.push(format!(
            "export const {} = {};",
            names[&contract.concept_type],
            renderer.node(&root, "")?
        ));
        lines.push(String::new());
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::contract::{Field, ForeignKeyMeta};

    #[test]
    fn one_to_many_projection_emits_target_before_user_without_tdz_inversion() {
        let processo_consultar = Contract {
            concept_type: "processo_consultar".to_owned(),
            model_name: "ProcessoConsultar".to_owned(),
            fields: vec![Field {
                name: "publicacoes".to_owned(),
                required: true,
                nullable: false,
                value: Node::List {
                    item: Box::new(Node::Ref(Reference::Embedded {
                        meta: ForeignKeyMeta {
                            concept_type: "publicacao".to_owned(),
                            columns: vec!["processo_id".to_owned()],
                            referenced_columns: vec!["id".to_owned()],
                        },
                    })),
                    item_nullable: false,
                    declared_type: None,
                },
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

        let rendered =
            render_zod(&[processo_consultar, publicacao], ZodImport::Zod).expect("render zod");
        let publicacao_pos = rendered
            .find("export const PublicacaoSchema")
            .expect("PublicacaoSchema emitted");
        let processo_pos = rendered
            .find("export const ProcessoConsultarSchema")
            .expect("ProcessoConsultarSchema emitted");
        assert!(
            publicacao_pos < processo_pos,
            "PublicacaoSchema must precede ProcessoConsultarSchema to avoid JS TDZ ReferenceError:\n{rendered}"
        );
        assert!(
            !rendered.contains("z.lazy"),
            "acyclic 1:N projection must not need z.lazy:\n{rendered}"
        );
    }

    #[test]
    fn cyclic_embedded_list_uses_lazy_wrapper() {
        let alpha = Contract {
            concept_type: "alpha".to_owned(),
            model_name: "Alpha".to_owned(),
            fields: vec![Field {
                name: "betas".to_owned(),
                required: true,
                nullable: false,
                value: Node::List {
                    item: Box::new(Node::Ref(Reference::Embedded {
                        meta: ForeignKeyMeta {
                            concept_type: "beta".to_owned(),
                            columns: vec!["alpha_id".to_owned()],
                            referenced_columns: vec!["id".to_owned()],
                        },
                    })),
                    item_nullable: false,
                    declared_type: None,
                },
            }],
        };
        let beta = Contract {
            concept_type: "beta".to_owned(),
            model_name: "Beta".to_owned(),
            fields: vec![Field {
                name: "alphas".to_owned(),
                required: true,
                nullable: false,
                value: Node::List {
                    item: Box::new(Node::Ref(Reference::Embedded {
                        meta: ForeignKeyMeta {
                            concept_type: "alpha".to_owned(),
                            columns: vec!["beta_id".to_owned()],
                            referenced_columns: vec!["id".to_owned()],
                        },
                    })),
                    item_nullable: false,
                    declared_type: None,
                },
            }],
        };

        let rendered = render_zod(&[alpha, beta], ZodImport::Zod).expect("render cyclic zod");
        assert!(
            rendered.contains("z.lazy(() => AlphaSchema)"),
            "expected z.lazy(() => AlphaSchema) in:\n{rendered}"
        );
    }

    #[test]
    fn missing_embedded_target_is_rejected() {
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
        let err = render_zod(&[broken], ZodImport::Zod).unwrap_err();
        assert!(
            matches!(err, SchemaError::Reference(ref msg) if msg.contains("missing_author")),
            "{err:?}"
        );
    }
}
