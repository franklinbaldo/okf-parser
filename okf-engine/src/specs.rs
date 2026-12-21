//! Type specifications: the document every producer-defined type in use may be
//! required to have, and the fields that document may require.
//!
//! OKF v0.2 only requires `type` to be non-empty, so a producer can invent a
//! type and keep a green check while its frontmatter changes underneath its
//! consumers. These rules close that gap without inventing taxonomy: the
//! document path is *derived* from the type name through a template (a
//! `spec:` field would be a second fact free to disagree), and a document's
//! `## Required fields` table names the frontmatter each concept must author.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::{fmt, fs, io};

use serde::Serialize;
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::write::create_exclusive;
#[cfg(test)]
use crate::write::create_new;
use crate::{Code, ConceptRecord, Diagnostic, Severity};

/// The placeholder a specification template must contain.
pub const SLUG_PLACEHOLDER: &str = "{slug}";

/// A specification template that cannot address any type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecTemplateError {
    pub template: String,
}

impl fmt::Display for SpecTemplateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "specification template must contain {SLUG_PLACEHOLDER}: {:?}",
            self.template
        )
    }
}

impl std::error::Error for SpecTemplateError {}

/// A template that contains `{slug}`, so it can address every type.
#[derive(Debug, Clone, Copy)]
pub struct SpecTemplate<'a>(&'a str);

impl<'a> SpecTemplate<'a> {
    pub fn new(template: &'a str) -> Result<Self, SpecTemplateError> {
        if template.contains(SLUG_PLACEHOLDER) {
            Ok(Self(template))
        } else {
            Err(SpecTemplateError {
                template: template.to_owned(),
            })
        }
    }

    pub fn as_str(self) -> &'a str {
        self.0
    }

    /// The bundle-relative document path expected for `concept_type`, or
    /// `None` when the type has no slug (a non-Latin name can produce none).
    pub fn relative_path(self, concept_type: &str) -> Option<String> {
        let slug = type_slug(concept_type);
        (!slug.is_empty()).then(|| self.0.replace(SLUG_PLACEHOLDER, &slug))
    }
}

/// Python's `str.isspace`, which the slug rules were written against: Unicode
/// whitespace plus the information separators U+001C..U+001F.
fn is_space(character: char) -> bool {
    character.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&character)
}

/// The filesystem-safe slug of one producer-defined type.
///
/// Compatibility decomposition drops accents and cedillas, whitespace and `/`
/// become hyphens, every other character outside `[a-z0-9-]` is removed, and
/// hyphen runs collapse.
pub fn type_slug(concept_type: &str) -> String {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SlugState {
        Empty,
        Word,
        PendingHyphen,
    }

    let mut slug = String::with_capacity(concept_type.len());
    let mut state = SlugState::Empty;
    for character in concept_type
        .nfkd()
        .filter(|character| !is_combining_mark(*character))
        .flat_map(char::to_lowercase)
    {
        if is_space(character) || character == '/' || character == '-' {
            if state == SlugState::Word {
                state = SlugState::PendingHyphen;
            }
        } else if character.is_ascii_lowercase() || character.is_ascii_digit() {
            if state == SlugState::PendingHyphen {
                slug.push('-');
            }
            slug.push(character);
            state = SlugState::Word;
        }
    }
    slug
}

fn severity(normative: bool) -> Severity {
    if normative {
        Severity::Error
    } else {
        Severity::Warning
    }
}

/// `OKF010`: every type in use whose derived specification document is absent.
///
/// Advisory unless `normative`: a bundle mid-adoption legitimately has legacy
/// types without a document, which is not an OKF v0.2 defect.
pub fn missing_type_specs<'a>(
    root: &Path,
    concept_types: impl IntoIterator<Item = &'a str>,
    template: SpecTemplate<'_>,
    normative: bool,
) -> Vec<Diagnostic> {
    missing_type_specs_with_severity(root, concept_types, template, severity(normative))
}

pub(crate) fn missing_type_specs_with_severity<'a>(
    root: &Path,
    concept_types: impl IntoIterator<Item = &'a str>,
    template: SpecTemplate<'_>,
    severity: Severity,
) -> Vec<Diagnostic> {
    let types: BTreeSet<&str> = concept_types
        .into_iter()
        .filter(|kind| !kind.is_empty())
        .collect();
    let mut diagnostics = Vec::new();
    for concept_type in types {
        let (path, message) = match template.relative_path(concept_type) {
            None => (
                template.as_str().to_owned(),
                format!(r#"type "{concept_type}" has no slug usable as a document path"#),
            ),
            Some(relative) if root.join(&relative).is_file() => continue,
            Some(relative) => (
                relative,
                format!(r#"type "{concept_type}" has no specification document"#),
            ),
        };
        diagnostics.push(Diagnostic {
            code: Code::Okf010,
            severity,
            path,
            message,
        });
    }
    diagnostics
}

/// Python's `str.casefold`: full Unicode case folding, so `Required ﬁelds`
/// (with the `ﬁ` ligature) names the same section as `required fields`.
fn casefold(text: &str) -> String {
    caseless::default_case_fold_str(text)
}

/// Python's `str.splitlines`: every Unicode line boundary, `\r\n` as one.
pub fn split_lines(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let boundary = rest.char_indices().find(|(_, c)| {
            matches!(
                c,
                '\n' | '\r'
                    | '\u{0b}'
                    | '\u{0c}'
                    | '\u{1c}'
                    | '\u{1d}'
                    | '\u{1e}'
                    | '\u{85}'
                    | '\u{2028}'
                    | '\u{2029}'
            )
        });
        Some(match boundary {
            None => std::mem::take(&mut rest),
            Some((index, character)) => {
                let line = &rest[..index];
                let mut next = index + character.len_utf8();
                if character == '\r' && rest[next..].starts_with('\n') {
                    next += 1;
                }
                rest = &rest[next..];
                line
            }
        })
    })
}

fn fence_open(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let len = trimmed.chars().take_while(|&c| c == first).count();
    if len < 3 {
        return None;
    }
    if first == '`' && trimmed[len..].contains('`') {
        return None;
    }
    Some((first, len))
}

fn fence_close(trimmed: &str, marker: char, min_len: usize) -> bool {
    let len = trimmed.chars().take_while(|&c| c == marker).count();
    len >= min_len && trimmed[len..].trim_matches(is_space).is_empty()
}

fn first_table_cell(row: &str) -> &str {
    row.trim_matches('|')
        .split('|')
        .next()
        .unwrap_or_default()
        .trim_matches(is_space)
}

fn is_separator_cell(cell: &str) -> bool {
    !cell.is_empty() && cell.chars().all(|c| c == '-' || c == ':')
}

fn push_field(fields: &mut Vec<String>, cell: &str) {
    let field = cell.trim_matches('`').trim_matches(is_space);
    if !field.is_empty() && !fields.iter().any(|known| known == field) {
        fields.push(field.to_owned());
    }
}

/// The first column of a document's `## Required fields` pipe table.
///
/// Specifications stay ordinary Markdown; this recognizes only the small
/// explicit contract OKF producer specs already use.
pub fn required_fields(spec: &str) -> Vec<String> {
    #[derive(Clone, Copy)]
    enum TablePhase<'a> {
        SeekingHeader,
        SeekingSeparator,
        PendingFirstCell(&'a str),
        Rows,
        Done,
    }

    #[derive(Clone, Copy)]
    enum Section<'a> {
        Outside,
        InRequired(TablePhase<'a>),
    }

    impl<'a> Section<'a> {
        fn close_active_table(self, fields: &mut Vec<String>) -> Self {
            match self {
                Self::InRequired(TablePhase::PendingFirstCell(cell)) => {
                    push_field(fields, cell);
                    Self::InRequired(TablePhase::Done)
                }
                Self::InRequired(TablePhase::SeekingSeparator | TablePhase::Rows) => {
                    Self::InRequired(TablePhase::Done)
                }
                other => other,
            }
        }
    }

    #[derive(Clone, Copy)]
    enum SpecScan<'a> {
        Normal(Section<'a>),
        InFence {
            marker: char,
            len: usize,
            resume: Section<'a>,
        },
    }

    let spec = spec.strip_prefix('\u{feff}').unwrap_or(spec);
    let mut scan = SpecScan::Normal(Section::Outside);
    let mut fields: Vec<String> = Vec::new();
    for line in split_lines(spec) {
        let stripped = line.trim_matches(is_space);
        match scan {
            SpecScan::InFence {
                marker,
                len,
                resume,
            } => {
                if fence_close(stripped, marker, len) {
                    scan = SpecScan::Normal(resume);
                }
            }
            SpecScan::Normal(section) => {
                if let Some((marker, len)) = fence_open(stripped) {
                    let resume = section.close_active_table(&mut fields);
                    scan = SpecScan::InFence {
                        marker,
                        len,
                        resume,
                    };
                    continue;
                }
                if let Some(heading) = stripped.strip_prefix("## ") {
                    let heading = casefold(heading.trim_matches(is_space));
                    match (section, heading.as_str()) {
                        (Section::InRequired(_), _) => {
                            section.close_active_table(&mut fields);
                            break;
                        }
                        (Section::Outside, "required fields") => {
                            scan = SpecScan::Normal(Section::InRequired(TablePhase::SeekingHeader));
                        }
                        _ => {}
                    }
                    continue;
                }
                if stripped.starts_with("# ") && matches!(section, Section::InRequired(_)) {
                    section.close_active_table(&mut fields);
                    break;
                }
                let Section::InRequired(phase) = section else {
                    continue;
                };
                if !stripped.starts_with('|') {
                    let next = section.close_active_table(&mut fields);
                    if matches!(next, Section::InRequired(TablePhase::Done)) {
                        break;
                    }
                    scan = SpecScan::Normal(next);
                    continue;
                }
                let first = first_table_cell(stripped);
                let next_phase = match phase {
                    TablePhase::SeekingHeader => {
                        if first.is_empty() || casefold(first) == "field" {
                            TablePhase::SeekingSeparator
                        } else if is_separator_cell(first) {
                            TablePhase::Rows
                        } else {
                            TablePhase::PendingFirstCell(first)
                        }
                    }
                    TablePhase::SeekingSeparator => {
                        if is_separator_cell(first) {
                            TablePhase::Rows
                        } else {
                            if !first.is_empty() && casefold(first) != "field" {
                                push_field(&mut fields, first);
                            }
                            TablePhase::Rows
                        }
                    }
                    TablePhase::PendingFirstCell(pending) => {
                        if is_separator_cell(first) {
                            TablePhase::Rows
                        } else {
                            push_field(&mut fields, pending);
                            if !first.is_empty() {
                                push_field(&mut fields, first);
                            }
                            TablePhase::Rows
                        }
                    }
                    TablePhase::Rows => {
                        if !first.is_empty() && !is_separator_cell(first) {
                            push_field(&mut fields, first);
                        }
                        TablePhase::Rows
                    }
                    TablePhase::Done => break,
                };
                scan = SpecScan::Normal(Section::InRequired(next_phase));
            }
        }
    }
    if let SpecScan::Normal(Section::InRequired(TablePhase::PendingFirstCell(cell))) = scan {
        push_field(&mut fields, cell);
    }
    fields
}

fn read_required_fields(root: &Path, template: SpecTemplate<'_>, kind: &str) -> Vec<String> {
    let Some(relative) = template.relative_path(kind) else {
        return Vec::new();
    };
    let path = root.join(relative);
    if !path.is_file() {
        return Vec::new();
    }
    fs::read_to_string(path)
        .map(|text| required_fields(&text))
        .unwrap_or_default()
}

/// `OKF011`: authored frontmatter missing a field its type's spec requires.
pub fn required_type_spec_fields(
    root: &Path,
    concepts: &[ConceptRecord],
    template: SpecTemplate<'_>,
    normative: bool,
) -> Vec<Diagnostic> {
    required_type_spec_fields_with_severity(root, concepts, template, severity(normative))
}

pub(crate) fn required_type_spec_fields_with_severity(
    root: &Path,
    concepts: &[ConceptRecord],
    template: SpecTemplate<'_>,
    severity: Severity,
) -> Vec<Diagnostic> {
    let mut required_by_type: HashMap<&str, Vec<String>> = HashMap::new();
    let mut diagnostics = Vec::new();
    for concept in concepts {
        let kind = concept.concept_type.as_str();
        if kind.is_empty() {
            continue;
        }
        let required = required_by_type
            .entry(kind)
            .or_insert_with(|| read_required_fields(root, template, kind));
        if required.is_empty() {
            continue;
        }
        let Ok(Value::Object(frontmatter)) = serde_json::from_str(&concept.frontmatter_json) else {
            continue;
        };
        for field in required.iter() {
            let missing = match frontmatter.get(field) {
                None | Some(Value::Null) => true,
                Some(Value::String(text)) => text.trim_matches(is_space).is_empty(),
                Some(_) => false,
            };
            if missing {
                diagnostics.push(Diagnostic {
                    code: Code::Okf011,
                    severity,
                    path: concept.path.clone(),
                    message: format!(
                        r#"type "{kind}" requires non-empty frontmatter field "{field}""#
                    ),
                });
            }
        }
    }
    diagnostics
}

/// Two or more types that derive the same document path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Collision {
    pub path: String,
    pub types: Vec<String>,
}

/// What scaffolding the missing specification documents did, or would do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Scaffold {
    pub created: Vec<String>,
    pub would_create: Vec<String>,
    pub collisions: Vec<Collision>,
    pub written: bool,
}

fn stub(concept_type: &str) -> String {
    format!(
        "---\ntype: Spec\n---\n\n# {concept_type}\n\n\
         TODO: describe this type's frontmatter fields and semantics.\n"
    )
}

/// What a scaffold call would do: the documents to create, or the
/// collisions that block every write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScaffoldPlan {
    Blocked(Vec<Collision>),
    /// `(type, bundle-relative path)` for each missing document.
    Ready(Vec<(String, String)>),
}

/// Plan a stub for every type in use whose derived document is missing.
pub fn plan_scaffold<'a>(
    root: &Path,
    concept_types: impl IntoIterator<Item = &'a str>,
    template: SpecTemplate<'_>,
) -> ScaffoldPlan {
    let types: BTreeSet<&str> = concept_types
        .into_iter()
        .filter(|kind| !kind.is_empty())
        .collect();
    let mut by_path: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for kind in types {
        if let Some(relative) = template.relative_path(kind) {
            by_path.entry(relative).or_default().push(kind);
        }
    }
    let collisions: Vec<Collision> = by_path
        .iter()
        .filter(|(_, types)| types.len() > 1)
        .map(|(path, types)| Collision {
            path: path.clone(),
            types: types.iter().map(|kind| (*kind).to_owned()).collect(),
        })
        .collect();
    if !collisions.is_empty() {
        return ScaffoldPlan::Blocked(collisions);
    }
    let to_create = by_path
        .into_iter()
        .filter(|(relative, _)| !root.join(relative).is_file())
        .map(|(relative, types)| (types[0].to_owned(), relative))
        .collect();
    ScaffoldPlan::Ready(to_create)
}

/// Carry out a plan. A collision blocks every write of the call, so a caller
/// never gets a partial scaffold silently missing the types it could not
/// resolve. Each document is created exclusively: one that appeared since
/// the plan was made is left exactly as it is and is not reported created.
pub fn commit_scaffold(root: &Path, plan: ScaffoldPlan, write: bool) -> io::Result<Scaffold> {
    let to_create = match plan {
        ScaffoldPlan::Blocked(collisions) => {
            return Ok(Scaffold {
                created: Vec::new(),
                would_create: Vec::new(),
                collisions,
                written: false,
            });
        }
        ScaffoldPlan::Ready(to_create) => to_create,
    };
    if !write {
        return Ok(Scaffold {
            created: Vec::new(),
            would_create: to_create.into_iter().map(|(_, path)| path).collect(),
            collisions: Vec::new(),
            written: false,
        });
    }
    let _lock = if !to_create.is_empty() && root.is_dir() {
        Some(crate::write::lock_bundle(root)?)
    } else {
        None
    };
    let mut created = Vec::with_capacity(to_create.len());
    let mut guard = crate::write::CreatedTreeGuard::new();
    for (kind, relative) in to_create {
        let destination = root.join(&relative);
        if let Some(parent) = destination.parent() {
            guard.ensure_dir(parent)?;
        }
        if create_exclusive(&destination, stub(&kind).as_bytes())? {
            guard.record_file(destination);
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

/// Create a minimal specification stub for every type in use that lacks one;
/// existing documents are never touched.
pub fn scaffold_missing_specs<'a>(
    root: &Path,
    concept_types: impl IntoIterator<Item = &'a str>,
    template: SpecTemplate<'_>,
    write: bool,
) -> io::Result<Scaffold> {
    commit_scaffold(root, plan_scaffold(root, concept_types, template), write)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_match_the_python_reference() {
        // Golden values produced by okf_parser.type_specs.type_slug.
        for (kind, slug) in [
            ("Reference", "reference"),
            ("Nota Técnica", "nota-tecnica"),
            ("Ação Civil Pública", "acao-civil-publica"),
            ("a/b c", "a-b-c"),
            ("  Spaced  Out ", "spaced-out"),
            ("ﬁ ligature", "fi-ligature"),
            ("Ǆ", "dz"),
            ("日本語", ""),
            ("a\u{1c}b", "a-b"),
            ("x--y", "x-y"),
            ("-lead-trail-", "lead-trail"),
            ("İstanbul", "istanbul"),
            ("ß straße", "strae"),
            ("Ⅻ roman", "xii-roman"),
            ("K kelvin", "k-kelvin"),
            ("a_b.c", "abc"),
            ("MixedCASE 42", "mixedcase-42"),
            ("Ω ohm", "ohm"),
            ("e\u{301}", "e"),
            ("under_score/slash", "underscore-slash"),
        ] {
            assert_eq!(type_slug(kind), slug, "{kind:?}");
        }
    }

    #[test]
    fn slugs_match_the_shared_conformance_cases() {
        // The same cases pin okf_parser.type_specs.type_slug.
        let cases: Vec<serde_json::Map<String, Value>> =
            serde_json::from_str(include_str!("../../conformance/type-spec-slugs.json")).unwrap();
        assert!(!cases.is_empty());
        for case in cases {
            let kind = case["concept_type"].as_str().unwrap();
            assert_eq!(type_slug(kind), case["slug"], "{}", case["name"]);
        }
    }

    #[test]
    fn a_template_without_the_placeholder_is_refused() {
        assert_eq!(
            SpecTemplate::new("docs/types.md").unwrap_err().to_string(),
            r#"specification template must contain {slug}: "docs/types.md""#
        );
    }

    #[test]
    fn required_fields_read_the_first_column_of_the_section_table() {
        let spec = "# Note\r\n\r\n## Required fields\r\n\r\n| Field | Meaning |\r\n\
                    |---|:--|\r\n| `owner` | who |\r\n| status | s |\r\n| owner | dup |\r\n\
                    ## Optional\n| later | x |\n";
        assert_eq!(required_fields(spec), ["owner", "status"]);
    }

    #[test]
    fn section_and_header_names_are_casefolded_like_python() {
        // `ﬁ` (U+FB01) casefolds to "fi"; plain lowercase would keep it.
        let spec = "## REQUIRED ﬁELDS\n| ﬁeld | x |\n|---|---|\n| `owner` | who |\n";
        assert_eq!(required_fields(spec), ["owner"]);
    }

    fn temp_root(name: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("okf-specs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn a_document_created_after_the_plan_is_never_overwritten() {
        let root = temp_root("race");
        let template = SpecTemplate::new("docs/{slug}.md").unwrap();
        let plan = plan_scaffold(&root, ["Rotina", "Outra"], template);
        // Another writer creates one planned document before the commit.
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("docs/rotina.md"), "authored elsewhere").unwrap();

        let scaffold = commit_scaffold(&root, plan, true).unwrap();

        assert_eq!(scaffold.created, ["docs/outra.md"]);
        assert_eq!(
            fs::read_to_string(root.join("docs/rotina.md")).unwrap(),
            "authored elsewhere"
        );
        let leftovers: Vec<_> = fs::read_dir(root.join("docs"))
            .unwrap()
            .filter_map(|entry| entry.unwrap().file_name().into_string().ok())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn exclusive_creation_reports_an_existing_file_and_leaves_it() {
        let root = temp_root("exclusive");
        let path = root.join("a.md");
        assert!(create_exclusive(&path, b"first").unwrap());
        assert!(!create_exclusive(&path, b"second").unwrap());
        assert!(!create_new(&path, b"third").unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), "first");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lines_split_like_python() {
        let lines: Vec<_> = split_lines("a\r\nb\rc\u{2028}d\n").collect();
        assert_eq!(lines, ["a", "b", "c", "d"]);
    }

    #[test]
    fn type_slug_collapses_runs_and_strips_edges() {
        assert_eq!(type_slug("---"), "");
        assert_eq!(type_slug("___"), "");
        assert_eq!(type_slug(" -a--b- "), "a-b");
        assert_eq!(type_slug("A_B/C--D"), "ab-c-d");
    }

    #[test]
    fn required_fields_ignores_fenced_blocks_and_subsequent_tables() {
        let spec = "\
# Spec

```markdown
## Required fields
| Field | Note |
|---|---|
| `inside_fence` | nope |
```

## Required fields

~~~
| `also_fenced` | nope |
~~~

| Field | Note |
|---|---|
| `owner` | who |
| status | state |

Trailing paragraph ending first table.

| `second_table_ignored` | nope |
|---|---|
";
        assert_eq!(required_fields(spec), ["owner", "status"]);
    }

    #[test]
    fn commit_scaffold_rolls_back_created_files_on_mid_loop_error() {
        let root = temp_root("rollback");
        let plan = ScaffoldPlan::Ready(vec![
            ("First".into(), "docs/first.md".into()),
            ("Second".into(), "docs/first.md/sub/second.md".into()),
        ]);
        let error = commit_scaffold(&root, plan, true).unwrap_err();
        assert!(
            !root.join("docs/first.md").exists(),
            "rollback failed after: {error}"
        );

        let template = SpecTemplate::new("docs/{slug}.md").unwrap();
        let blocked = plan_scaffold(&root, ["Foo Bar", "Foo/Bar"], template);
        assert!(matches!(blocked, ScaffoldPlan::Blocked(_)));
        let scaffold = commit_scaffold(&root, blocked, true).unwrap();
        assert!(!scaffold.written);
        assert_eq!(scaffold.collisions.len(), 1);
        assert!(scaffold.created.is_empty());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn required_fields_closes_table_on_fence_h1_handles_bom_and_non_field_headers() {
        let after_fence = "\u{feff}## Required fields\n\n| Field | Desc |\n|---|---|\n| `owner` | who |\n```\ncode\n```\n\n| `later` | nope |\n|---|---|\n";
        assert_eq!(required_fields(after_fence), ["owner"]);

        let h1_stop =
            "## Required fields\n\n# Appendix\n\n| Field | Desc |\n|---|---|\n| `nope` | x |\n";
        assert!(required_fields(h1_stop).is_empty());

        let renamed_header =
            "## Required fields\n\n| Name | Desc |\n|---|---|\n| `owner` | who |\n";
        assert_eq!(required_fields(renamed_header), ["owner"]);

        let headerless = "## Required fields\n\n| `only` | desc |\n";
        assert_eq!(required_fields(headerless), ["only"]);

        let dup_section = "## Required fields\n\n| Field | Desc |\n|---|---|\n| `a` | x |\n\n## Required fields\n\n| Field | Desc |\n|---|---|\n| `b` | y |\n";
        assert_eq!(required_fields(dup_section), ["a"]);
    }

    #[test]
    fn commit_scaffold_rolls_back_created_directories() {
        let root = temp_root("dir-rollback");
        let plan = ScaffoldPlan::Ready(vec![
            ("First".into(), "nested/dir/first.md".into()),
            ("Second".into(), "nested/dir/first.md/sub/second.md".into()),
        ]);
        let _ = commit_scaffold(&root, plan, true).unwrap_err();
        assert!(!root.join("nested").exists());
        fs::remove_dir_all(root).unwrap();
    }
}
