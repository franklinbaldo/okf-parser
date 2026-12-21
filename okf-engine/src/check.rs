//! The read-only bundle reports: `check`, its classification, and `inventory`.
//!
//! Each report is computed from one [`BundleData`] load, so the native
//! diagnostics stay the only authority on bundle semantics.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use serde::Serialize;

use crate::specs::{SpecTemplate, SpecTemplateError};
use crate::{
    BundleData, BundlePath, Diagnostic, LoadError, ReservedFile, Severity, discover_unfiltered,
    load_bundle,
};

/// How many documents a check reads at once.
pub const READ_CONCURRENCY: usize = 32;

/// Why a check could not produce a report.
#[derive(Debug)]
pub enum CheckError {
    Load(LoadError),
    SpecTemplate(SpecTemplateError),
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load(error) => error.fmt(f),
            Self::SpecTemplate(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for CheckError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Load(error) => Some(error),
            Self::SpecTemplate(error) => Some(error),
        }
    }
}

impl From<LoadError> for CheckError {
    fn from(error: LoadError) -> Self {
        Self::Load(error)
    }
}

impl From<SpecTemplateError> for CheckError {
    fn from(error: SpecTemplateError) -> Self {
        Self::SpecTemplate(error)
    }
}

/// The optional type-specification rules of a check.
#[derive(Debug, Clone, Copy, Default)]
pub struct SpecRules<'a> {
    /// Require every type in use to have the document this template derives.
    pub require_spec: Option<&'a str>,
    /// Report the spec rules as errors rather than warnings.
    pub normative: bool,
}

/// The validated type-specification policy of a check.
#[derive(Debug, Clone, Copy, Default)]
pub enum SpecPolicy<'a> {
    #[default]
    Disabled,
    Advisory(SpecTemplate<'a>),
    Normative(SpecTemplate<'a>),
}

impl<'a> SpecPolicy<'a> {
    pub fn from_rules(rules: SpecRules<'a>) -> Result<Self, SpecTemplateError> {
        match rules.require_spec {
            None => Ok(Self::Disabled),
            Some(template) => {
                let template = SpecTemplate::new(template)?;
                Ok(if rules.normative {
                    Self::Normative(template)
                } else {
                    Self::Advisory(template)
                })
            }
        }
    }

    pub fn from_parts(template: Option<SpecTemplate<'a>>, normative: bool) -> Self {
        match (template, normative) {
            (None, _) => Self::Disabled,
            (Some(template), false) => Self::Advisory(template),
            (Some(template), true) => Self::Normative(template),
        }
    }
}

/// How candidate Markdown participated in a check (explanatory, not a
/// second conformance mode).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Classification {
    pub concepts: Vec<String>,
    pub reserved: Vec<String>,
    pub ignored: Vec<String>,
    pub invalid_or_untyped: Vec<String>,
}

/// The result of checking one bundle.
#[derive(Debug, Clone, Serialize)]
pub struct CheckReport {
    pub root: String,
    pub conformant: bool,
    pub markdown_count: usize,
    pub concept_count: usize,
    pub reserved_count: usize,
    pub diagnostics: Vec<Diagnostic>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub classification: Option<Classification>,
}

/// Sort diagnostics by path, severity, code and message.
pub fn order(diagnostics: &mut [Diagnostic]) {
    diagnostics.sort_by(|a, b| {
        (&a.path, a.severity, a.code, &a.message).cmp(&(&b.path, b.severity, b.code, &b.message))
    });
}

/// Check the bundle at `root`: the native diagnostics, the optional
/// type-specification rules, and optionally a classification of every
/// candidate Markdown file.
pub fn check(
    root: &Path,
    exclude: &[String],
    rules: SpecRules<'_>,
    classify: bool,
) -> Result<CheckReport, CheckError> {
    let policy = SpecPolicy::from_rules(rules)?;
    let data = load_bundle(root, exclude, READ_CONCURRENCY)?;
    Ok(check_loaded_with_policy(&data, policy, classify)?)
}

/// Check one already-loaded bundle with a validated [`SpecPolicy`].
pub fn check_loaded_with_policy(
    data: &BundleData,
    policy: SpecPolicy<'_>,
    classify: bool,
) -> Result<CheckReport, LoadError> {
    let classification = classify.then(|| classification(data)).transpose()?;
    let mut diagnostics = data.diagnostics.clone();
    match policy {
        SpecPolicy::Disabled => {}
        SpecPolicy::Advisory(template) | SpecPolicy::Normative(template) => {
            let severity = match policy {
                SpecPolicy::Normative(_) => Severity::Error,
                SpecPolicy::Advisory(_) => Severity::Warning,
                SpecPolicy::Disabled => unreachable!(),
            };
            let bundle_root = Path::new(&data.root);
            let types = data.concepts.iter().map(|c| c.concept_type.as_str());
            diagnostics.extend(crate::specs::missing_type_specs_with_severity(
                bundle_root,
                types,
                template,
                severity,
            ));
            diagnostics.extend(crate::specs::required_type_spec_fields_with_severity(
                bundle_root,
                &data.concepts,
                template,
                severity,
            ));
        }
    }
    order(&mut diagnostics);
    Ok(CheckReport {
        conformant: !diagnostics.iter().any(|d| d.severity == Severity::Error),
        markdown_count: data.markdown_count,
        concept_count: data.concepts.len(),
        reserved_count: data.reserved.len(),
        root: data.root.clone(),
        diagnostics,
        classification,
    })
}

/// Check one already-loaded bundle, so a caller that needs the records too
/// (the Python relational validation) reads the same snapshot the report
/// describes.
pub fn check_loaded(
    data: &BundleData,
    template: Option<SpecTemplate<'_>>,
    normative: bool,
    classify: bool,
) -> Result<CheckReport, LoadError> {
    check_loaded_with_policy(data, SpecPolicy::from_parts(template, normative), classify)
}

/// Classify every candidate Markdown file against one load of the bundle.
///
/// The candidates come from an unfiltered walk (no `.okfignore`, no
/// `--exclude`), so a file the rules hid shows up as `ignored`.
pub fn classification(data: &BundleData) -> Result<Classification, LoadError> {
    let root = Path::new(&data.root);
    let all_concepts = data.concepts.iter().map(|c| c.path.as_str());
    let typed: BTreeSet<&str> = data
        .concepts
        .iter()
        .filter(|c| c.typed_name().is_some())
        .map(|c| c.path.as_str())
        .collect();
    let active: BTreeSet<&str> = all_concepts
        .chain(data.reserved.iter().map(|r| r.path.as_str()))
        .chain(data.diagnostics.iter().map(|d| d.path.as_str()))
        .collect();
    let reserved: BTreeSet<&str> = active
        .iter()
        .copied()
        .filter(|path| ReservedFile::of(Path::new(path)).is_some())
        .collect();
    let candidates = discover_unfiltered(root)?
        .iter()
        .map(|path| BundlePath::new(root, path).map(BundlePath::into_string))
        .collect::<Result<BTreeSet<_>, _>>()?;
    let owned = |paths: BTreeSet<&str>| paths.into_iter().map(str::to_owned).collect();
    Ok(Classification {
        ignored: candidates
            .iter()
            .filter(|path| !active.contains(path.as_str()))
            .cloned()
            .collect(),
        invalid_or_untyped: owned(
            active
                .iter()
                .copied()
                .filter(|path| !typed.contains(path) && !reserved.contains(path))
                .collect(),
        ),
        concepts: owned(typed),
        reserved: owned(reserved),
    })
}

/// How many concepts use one producer-defined type.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TypeCount {
    pub concept_type: String,
    pub concept_count: usize,
}

/// One concept's identity and content digests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ConceptDigest {
    pub concept_id: String,
    pub path: String,
    pub source_digest: String,
    pub parsed_digest: String,
}

/// Concepts counted by type, and optionally every concept's digests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Inventory {
    pub root: String,
    pub types: Vec<TypeCount>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digests: Option<Vec<ConceptDigest>>,
}

/// Count `data`'s concepts by type (untyped concepts count under `""`).
pub fn inventory(data: BundleData, digests: bool) -> Inventory {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for concept in &data.concepts {
        *counts.entry(concept.concept_type.as_str()).or_default() += 1;
    }
    let types = counts
        .into_iter()
        .map(|(concept_type, concept_count)| TypeCount {
            concept_type: concept_type.to_owned(),
            concept_count,
        })
        .collect();
    let digests = digests.then(|| {
        let mut rows: Vec<ConceptDigest> = data
            .concepts
            .into_iter()
            .map(|concept| ConceptDigest {
                concept_id: concept.concept_id,
                path: concept.path,
                source_digest: concept.source_digest,
                parsed_digest: concept.parsed_digest,
            })
            .collect();
        rows.sort_by(|a, b| a.path.cmp(&b.path));
        rows
    });
    Inventory {
        root: data.root,
        types,
        digests,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use crate::Code;

    use super::*;

    fn temp_bundle(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "okf-check-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn spec_policy_constructors_map_rules_and_parts() {
        assert!(matches!(
            SpecPolicy::from_rules(SpecRules::default()).unwrap(),
            SpecPolicy::Disabled
        ));
        assert!(matches!(
            SpecPolicy::from_rules(SpecRules {
                require_spec: Some("specs/{slug}.md"),
                normative: false,
            })
            .unwrap(),
            SpecPolicy::Advisory(_)
        ));
        assert!(matches!(
            SpecPolicy::from_rules(SpecRules {
                require_spec: Some("specs/{slug}.md"),
                normative: true,
            })
            .unwrap(),
            SpecPolicy::Normative(_)
        ));
        assert!(
            SpecPolicy::from_rules(SpecRules {
                require_spec: Some("specs/missing.md"),
                normative: false,
            })
            .is_err()
        );

        let template = SpecTemplate::new("specs/{slug}.md").unwrap();
        assert!(matches!(
            SpecPolicy::from_parts(None, true),
            SpecPolicy::Disabled
        ));
        assert!(matches!(
            SpecPolicy::from_parts(Some(template), false),
            SpecPolicy::Advisory(_)
        ));
        assert!(matches!(
            SpecPolicy::from_parts(Some(template), true),
            SpecPolicy::Normative(_)
        ));
    }

    #[test]
    fn check_loaded_with_policy_applies_disabled_advisory_and_normative_modes() {
        let root = temp_bundle("policy");
        fs::write(root.join("a.md"), "---\ntype: CustomType\n---\n# A\n").unwrap();
        let data = load_bundle(&root, &[], 1).unwrap();
        let template = SpecTemplate::new("specs/{slug}.md").unwrap();

        let disabled = check_loaded_with_policy(&data, SpecPolicy::Disabled, false).unwrap();
        assert!(disabled.conformant);
        assert!(disabled.diagnostics.is_empty());

        let advisory =
            check_loaded_with_policy(&data, SpecPolicy::Advisory(template), false).unwrap();
        assert!(advisory.conformant);
        assert_eq!(advisory.diagnostics.len(), 1);
        assert_eq!(advisory.diagnostics[0].code, Code::Okf010);
        assert_eq!(advisory.diagnostics[0].severity, Severity::Warning);

        let normative =
            check_loaded_with_policy(&data, SpecPolicy::Normative(template), false).unwrap();
        assert!(!normative.conformant);
        assert_eq!(normative.diagnostics.len(), 1);
        assert_eq!(normative.diagnostics[0].code, Code::Okf010);
        assert_eq!(normative.diagnostics[0].severity, Severity::Error);

        fs::remove_dir_all(root).unwrap();
    }
}
