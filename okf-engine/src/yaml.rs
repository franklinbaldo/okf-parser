use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::num::NonZeroUsize;

use serde_json::{Map, Value};
use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser, Tag};
use yaml_rust2::scanner::{Marker, ScanError, TScalarStyle};

const PREFERRED_KEYS: &[&str] = &["type", "title", "description"];
const UNSAFE_VALUE_PREFIXES: &[char] = &[
    '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"', '%', '@', '`',
];

enum MappingEntry {
    Key,
    Value(String),
    MergeValue,
}

enum KeyKind {
    Normal,
    Merge,
}

enum ScalarTag {
    Untagged,
    ExplicitNull,
    ExplicitOther,
}

impl ScalarTag {
    fn classify(tag: Option<&Tag>) -> Self {
        match tag {
            None => Self::Untagged,
            Some(tag) if tag.handle == "tag:yaml.org,2002:" && tag.suffix == "null" => {
                Self::ExplicitNull
            }
            Some(_) => Self::ExplicitOther,
        }
    }
}

enum RootState {
    Empty,
    Complete(Value),
}

enum LoaderState {
    Running {
        root: RootState,
        stack: Vec<(Container, Option<NonZeroUsize>)>,
        anchors: HashMap<NonZeroUsize, Value>,
        lossy_tags: BTreeSet<String>,
    },
    Failed(StructureError),
    MultipleDocuments,
}

struct Loader {
    state: LoaderState,
}

impl Default for Loader {
    fn default() -> Self {
        Self {
            state: LoaderState::Running {
                root: RootState::Empty,
                stack: Vec::new(),
                anchors: HashMap::new(),
                lossy_tags: BTreeSet::new(),
            },
        }
    }
}

/// A YAML stream that scanned but does not describe a JSON-shaped document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StructureError {
    MergeItemNotMapping,
    MergeValueNotMapping,
    DuplicateKey(String),
    NonStringKey,
    UnexpectedEnd,
    KeyWithoutValue,
    UnknownAnchor,
}

impl fmt::Display for StructureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MergeItemNotMapping => f.write_str("YAML merge sequence items must be mappings"),
            Self::MergeValueNotMapping => f.write_str("YAML merge value must be a mapping"),
            Self::DuplicateKey(key) => write!(f, "duplicated key in mapping: {key}"),
            Self::NonStringKey => f.write_str("frontmatter keys must be strings"),
            Self::UnexpectedEnd => f.write_str("unexpected YAML collection end"),
            Self::KeyWithoutValue => f.write_str("mapping key has no value"),
            Self::UnknownAnchor => f.write_str("frontmatter contains a cyclic YAML anchor"),
        }
    }
}

/// Why a frontmatter block is not an OKF mapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrontmatterError {
    Scan(ScanError),
    Structure(StructureError),
    MultipleDocuments,
    NotAMapping,
}

impl fmt::Display for FrontmatterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Scan(error) => write!(f, "invalid YAML frontmatter: {error}"),
            Self::Structure(error) => write!(f, "invalid YAML frontmatter: {error}"),
            Self::MultipleDocuments => {
                f.write_str("invalid YAML frontmatter: multiple documents are not supported")
            }
            Self::NotAMapping => f.write_str("frontmatter must be a YAML mapping"),
        }
    }
}

impl std::error::Error for FrontmatterError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Scan(error) => Some(error),
            _ => None,
        }
    }
}

enum Container {
    Sequence(Vec<Value>),
    Mapping {
        explicit: Map<String, Value>,
        merged: Vec<Map<String, Value>>,
        entry: MappingEntry,
    },
}

enum EndKind {
    Sequence,
    Mapping,
}

enum LoadFailure {
    Structure(StructureError),
    MultipleDocuments,
}

/// Standard tags whose values have a JSON representation. Scalars keep their
/// spelling (typed scalars stay strings). Any other tag, such as `!!binary`,
/// `!!set` or an application tag, has no faithful JSON form: the value keeps
/// its written spelling or structure, and the tag is reported (OKF102) so a
/// concept is never dropped over one field.
const JSON_TAGS: &[&str] = &[
    "str",
    "null",
    "bool",
    "int",
    "float",
    "timestamp",
    "map",
    "seq",
];

fn note_tag(lossy_tags: &mut BTreeSet<String>, tag: Option<&Tag>) {
    let Some(tag) = tag else {
        return;
    };
    let yaml = tag.handle == "tag:yaml.org,2002:";
    let standard = yaml && JSON_TAGS.contains(&tag.suffix.as_str());
    let non_specific = tag.handle == "!" && tag.suffix.is_empty();
    if standard || non_specific {
        return;
    }
    let handle = if yaml { "!!" } else { tag.handle.as_str() };
    lossy_tags.insert(format!("{handle}{}", tag.suffix));
}

fn insert(
    root: &mut RootState,
    stack: &mut [(Container, Option<NonZeroUsize>)],
    anchors: &mut HashMap<NonZeroUsize, Value>,
    value: Value,
    anchor: Option<NonZeroUsize>,
    key_kind: KeyKind,
) -> Result<(), LoadFailure> {
    if let Some(id) = anchor {
        anchors.insert(id, value.clone());
    }
    let Some((parent, _)) = stack.last_mut() else {
        return match root {
            RootState::Empty => {
                *root = RootState::Complete(value);
                Ok(())
            }
            RootState::Complete(_) => Err(LoadFailure::MultipleDocuments),
        };
    };
    match parent {
        Container::Sequence(values) => {
            values.push(value);
            Ok(())
        }
        Container::Mapping {
            explicit,
            merged,
            entry,
        } => match std::mem::replace(entry, MappingEntry::Key) {
            MappingEntry::Key => match (key_kind, value) {
                (KeyKind::Merge, Value::String(_)) => {
                    *entry = MappingEntry::MergeValue;
                    Ok(())
                }
                (KeyKind::Normal, Value::String(name)) => {
                    *entry = MappingEntry::Value(name);
                    Ok(())
                }
                _ => Err(LoadFailure::Structure(StructureError::NonStringKey)),
            },
            MappingEntry::MergeValue => {
                let mappings = match value {
                    Value::Object(mapping) => vec![mapping],
                    Value::Array(items) => items
                        .into_iter()
                        .map(|item| match item {
                            Value::Object(mapping) => Ok(mapping),
                            _ => Err(LoadFailure::Structure(StructureError::MergeItemNotMapping)),
                        })
                        .collect::<Result<Vec<_>, _>>()?,
                    _ => {
                        return Err(LoadFailure::Structure(StructureError::MergeValueNotMapping));
                    }
                };
                merged.extend(mappings);
                Ok(())
            }
            MappingEntry::Value(name) => {
                if explicit.contains_key(&name) {
                    Err(LoadFailure::Structure(StructureError::DuplicateKey(name)))
                } else {
                    explicit.insert(name, value);
                    Ok(())
                }
            }
        },
    }
}

fn finish(
    root: &mut RootState,
    stack: &mut Vec<(Container, Option<NonZeroUsize>)>,
    anchors: &mut HashMap<NonZeroUsize, Value>,
    expected: EndKind,
) -> Result<(), LoadFailure> {
    let Some((container, anchor)) = stack.pop() else {
        return Err(LoadFailure::Structure(StructureError::UnexpectedEnd));
    };
    let value = match (expected, container) {
        (EndKind::Sequence, Container::Sequence(values)) => Value::Array(values),
        (
            EndKind::Mapping,
            Container::Mapping {
                mut explicit,
                merged,
                entry: MappingEntry::Key,
            },
        ) => {
            // Explicit keys always take precedence over merged keys regardless of
            // source order; earlier merged mappings win over later ones.
            for mapping in merged {
                for (key, value) in mapping {
                    explicit.entry(key).or_insert(value);
                }
            }
            Value::Object(explicit)
        }
        (
            EndKind::Mapping,
            Container::Mapping {
                entry: MappingEntry::Value(_) | MappingEntry::MergeValue,
                ..
            },
        ) => return Err(LoadFailure::Structure(StructureError::KeyWithoutValue)),
        (EndKind::Sequence, Container::Mapping { .. })
        | (EndKind::Mapping, Container::Sequence(_)) => {
            return Err(LoadFailure::Structure(StructureError::UnexpectedEnd));
        }
    };
    insert(root, stack, anchors, value, anchor, KeyKind::Normal)
}

fn step(
    root: &mut RootState,
    stack: &mut Vec<(Container, Option<NonZeroUsize>)>,
    anchors: &mut HashMap<NonZeroUsize, Value>,
    lossy_tags: &mut BTreeSet<String>,
    event: Event,
) -> Result<(), LoadFailure> {
    match event {
        Event::DocumentStart => {
            if matches!(root, RootState::Complete(_)) {
                return Err(LoadFailure::MultipleDocuments);
            }
        }
        Event::SequenceStart(anchor, tag) => {
            note_tag(lossy_tags, tag.as_ref());
            stack.push((Container::Sequence(Vec::new()), NonZeroUsize::new(anchor)));
        }
        Event::MappingStart(anchor, tag) => {
            note_tag(lossy_tags, tag.as_ref());
            stack.push((
                Container::Mapping {
                    explicit: Map::new(),
                    merged: Vec::new(),
                    entry: MappingEntry::Key,
                },
                NonZeroUsize::new(anchor),
            ));
        }
        Event::SequenceEnd => finish(root, stack, anchors, EndKind::Sequence)?,
        Event::MappingEnd => finish(root, stack, anchors, EndKind::Mapping)?,
        Event::Scalar(value, style, anchor, tag) => {
            note_tag(lossy_tags, tag.as_ref());
            let key_kind = if style == TScalarStyle::Plain
                && value == "<<"
                && tag
                    .as_ref()
                    .is_none_or(|t| t.handle == "tag:yaml.org,2002:" && t.suffix == "merge")
            {
                KeyKind::Merge
            } else {
                KeyKind::Normal
            };
            let is_null = matches!(
                (ScalarTag::classify(tag.as_ref()), style, value.as_str()),
                (ScalarTag::ExplicitNull, _, _)
                    | (
                        ScalarTag::Untagged,
                        TScalarStyle::Plain,
                        "" | "~" | "null" | "Null" | "NULL"
                    )
            );
            insert(
                root,
                stack,
                anchors,
                if is_null {
                    Value::Null
                } else {
                    Value::String(value)
                },
                NonZeroUsize::new(anchor),
                key_kind,
            )?;
        }
        Event::Alias(anchor) => {
            let value = NonZeroUsize::new(anchor)
                .and_then(|id| anchors.get(&id))
                .cloned()
                .ok_or(LoadFailure::Structure(StructureError::UnknownAnchor))?;
            insert(root, stack, anchors, value, None, KeyKind::Normal)?;
        }
        _ => {}
    }
    Ok(())
}

impl MarkedEventReceiver for Loader {
    fn on_event(&mut self, event: Event, _marker: Marker) {
        let LoaderState::Running {
            root,
            stack,
            anchors,
            lossy_tags,
        } = &mut self.state
        else {
            return;
        };
        if let Err(failure) = step(root, stack, anchors, lossy_tags, event) {
            self.state = match failure {
                LoadFailure::Structure(error) => LoaderState::Failed(error),
                LoadFailure::MultipleDocuments => LoaderState::MultipleDocuments,
            };
        }
    }
}

fn preferred_rank(key: &str) -> usize {
    PREFERRED_KEYS
        .iter()
        .position(|candidate| *candidate == key)
        .unwrap_or(PREFERRED_KEYS.len())
}

pub(crate) fn is_simple_key(key: &str) -> bool {
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes.all(|value| value.is_ascii_alphanumeric() || matches!(value, b'_' | b'.' | b'-'))
}

pub(crate) fn is_canonical_plain_scalar(value: &str) -> bool {
    value == value.trim()
        && !value.ends_with(':')
        && !value.contains('\t')
        && !value.contains('#')
        && !value.contains(": ")
        && !value
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{85}' | '\u{2028}' | '\u{2029}'))
        && !value
            .chars()
            .next()
            .is_some_and(|first| UNSAFE_VALUE_PREFIXES.contains(&first))
}

fn key_follows(previous: &str, current: &str) -> bool {
    let previous_rank = preferred_rank(previous);
    let current_rank = preferred_rank(current);
    if current_rank != previous_rank {
        return current_rank > previous_rank;
    }
    current_rank == PREFERRED_KEYS.len() && current > previous
}

fn try_parse_canonical_mapping(source: &str) -> Option<Map<String, Value>> {
    if source.is_empty() {
        return Some(Map::new());
    }
    let mut result = Map::new();
    let mut previous: Option<&str> = None;
    for line in source.split('\n') {
        let (key, remainder) = line.split_once(':')?;
        if !is_simple_key(key) {
            return None;
        }
        if let Some(prior) = previous
            && !key_follows(prior, key)
        {
            return None;
        }
        let value = if remainder.is_empty() {
            ""
        } else {
            let value = remainder.strip_prefix(' ')?;
            if value.starts_with(' ') {
                return None;
            }
            value
        };
        if !is_canonical_plain_scalar(value) {
            return None;
        }
        let parsed = if matches!(value, "" | "~" | "null" | "Null" | "NULL") {
            Value::Null
        } else {
            Value::String(value.into())
        };
        if result.insert(key.into(), parsed).is_some() {
            return None;
        }
        previous = Some(key);
    }
    Some(result)
}

/// A frontmatter mapping plus the tags whose meaning it could not carry.
#[derive(Debug)]
pub struct Frontmatter {
    pub mapping: Map<String, Value>,
    /// Tags with no JSON representation, spelled `!!binary` / `!local`, sorted.
    pub lossy_tags: Vec<String>,
}

#[cfg(test)]
fn parse_mapping_yaml(source: &str) -> Result<Map<String, Value>, FrontmatterError> {
    parse_frontmatter_yaml(source).map(|parsed| parsed.mapping)
}

fn parse_frontmatter_yaml(source: &str) -> Result<Frontmatter, FrontmatterError> {
    let mut parser = Parser::new_from_str(source);
    let mut loader = Loader::default();
    parser
        .load(&mut loader, true)
        .map_err(FrontmatterError::Scan)?;
    match loader.state {
        LoaderState::Failed(error) => Err(FrontmatterError::Structure(error)),
        LoaderState::MultipleDocuments => Err(FrontmatterError::MultipleDocuments),
        LoaderState::Running {
            root,
            stack,
            lossy_tags,
            ..
        } => {
            if !stack.is_empty() {
                return Err(FrontmatterError::Structure(StructureError::UnexpectedEnd));
            }
            let value = match root {
                RootState::Empty => Value::Null,
                RootState::Complete(value) => value,
            };
            let mapping = match value {
                Value::Null => Map::new(),
                Value::Object(mapping) => mapping,
                _ => return Err(FrontmatterError::NotAMapping),
            };
            Ok(Frontmatter {
                mapping,
                lossy_tags: lossy_tags.into_iter().collect(),
            })
        }
    }
}

pub fn parse_mapping(source: &str) -> Result<Map<String, Value>, FrontmatterError> {
    parse_frontmatter(source).map(|parsed| parsed.mapping)
}

pub fn parse_frontmatter(source: &str) -> Result<Frontmatter, FrontmatterError> {
    if let Some(mapping) = try_parse_canonical_mapping(source) {
        return Ok(Frontmatter {
            mapping,
            lossy_tags: Vec::new(),
        });
    }
    parse_frontmatter_yaml(source)
}

/// Key order of the canonical JSON: UTF-16 code units (RFC 8785), compared
/// lazily so ordering allocates nothing.
fn utf16_order(left: &str, right: &str) -> Ordering {
    left.encode_utf16().cmp(right.encode_utf16())
}

fn write_json_string(value: &str, output: &mut Vec<u8>) {
    serde_json::to_writer(output, value).expect("serializing a str into a Vec cannot fail");
}

fn write_object(object: &Map<String, Value>, output: &mut Vec<u8>) {
    let mut entries: Vec<(&String, &Value)> = object.iter().collect();
    entries.sort_unstable_by(|(left, _), (right, _)| utf16_order(left, right));
    output.push(b'{');
    for (index, (key, value)) in entries.into_iter().enumerate() {
        if index > 0 {
            output.push(b',');
        }
        write_json_string(key, output);
        output.push(b':');
        write_value(value, output);
    }
    output.push(b'}');
}

/// Write `value` as compact JSON with every object's keys in UTF-16 order.
fn write_value(value: &Value, output: &mut Vec<u8>) {
    match value {
        Value::Object(object) => write_object(object, output),
        Value::Array(values) => {
            output.push(b'[');
            for (index, value) in values.iter().enumerate() {
                if index > 0 {
                    output.push(b',');
                }
                write_value(value, output);
            }
            output.push(b']');
        }
        Value::String(text) => write_json_string(text, output),
        other => serde_json::to_writer(output, other)
            .expect("serializing a JSON scalar into a Vec cannot fail"),
    }
}

fn into_string(output: Vec<u8>) -> String {
    String::from_utf8(output).expect("serde_json writes UTF-8")
}

pub fn sorted_json(mapping: &Map<String, Value>) -> String {
    let mut output = Vec::new();
    write_object(mapping, &mut output);
    into_string(output)
}

/// `value` as canonical JSON: compact, every object's keys in UTF-16 order.
pub fn canonical_json(value: &Value) -> String {
    let mut output = Vec::new();
    write_value(value, &mut output);
    into_string(output)
}

/// The canonical `[frontmatter, body]` pair the parsed digest is taken over.
pub fn canonical_parsed(mapping: &Map<String, Value>, body: &str) -> String {
    let mut output = Vec::with_capacity(body.len() + 64);
    output.push(b'[');
    write_object(mapping, &mut output);
    output.push(b',');
    write_json_string(body, &mut output);
    output.push(b']');
    into_string(output)
}

#[cfg(test)]
mod tests {
    use super::{
        FrontmatterError, StructureError, canonical_parsed, parse_frontmatter, parse_mapping,
        parse_mapping_yaml, sorted_json, try_parse_canonical_mapping,
    };
    use serde_json::{Map, Value, json};

    /// The writer this module used before it borrowed: clone into a `Value`,
    /// sort keys by an allocated UTF-16 vector, serialize each piece.
    fn reference(value: &Value, output: &mut String) {
        match value {
            Value::Object(object) => {
                output.push('{');
                let mut entries = object.iter().collect::<Vec<_>>();
                entries.sort_by_key(|(key, _)| key.encode_utf16().collect::<Vec<_>>());
                for (index, (key, value)) in entries.into_iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }
                    output.push_str(&serde_json::to_string(key).unwrap());
                    output.push(':');
                    reference(value, output);
                }
                output.push('}');
            }
            Value::Array(values) => {
                output.push('[');
                for (index, value) in values.iter().enumerate() {
                    if index > 0 {
                        output.push(',');
                    }
                    reference(value, output);
                }
                output.push(']');
            }
            other => output.push_str(&serde_json::to_string(other).unwrap()),
        }
    }

    fn tricky_mapping() -> Map<String, Value> {
        // UTF-16 puts U+10000 (a 0xD800 surrogate) before U+FFFF; UTF-8
        // and char order put it after.
        let value = json!({
            "\u{10000}": "astral",
            "\u{ffff}": "bmp",
            "type": "Note",
            "b": [1, "two", null, true, {"z": 1, "a": [{"y": 2, "x": 1}]}],
            "a\"quote": "line\nbreak\t\u{1}",
            "é": 1.5,
            "": {}
        });
        let Value::Object(mapping) = value else {
            unreachable!()
        };
        mapping
    }

    #[test]
    fn canonical_writer_is_byte_identical_to_the_reference() {
        let mapping = tricky_mapping();
        let mut expected = String::new();
        reference(&Value::Object(mapping.clone()), &mut expected);
        assert_eq!(sorted_json(&mapping), expected);

        let body = "# Título\n\n\"quoted\" \u{1F600}\n";
        let mut expected = String::new();
        reference(
            &Value::Array(vec![
                Value::Object(mapping.clone()),
                Value::String(body.into()),
            ]),
            &mut expected,
        );
        assert_eq!(canonical_parsed(&mapping, body), expected);
    }

    #[test]
    fn canonical_keys_follow_utf16_order() {
        let json = sorted_json(&tricky_mapping());
        assert!(json.find("\u{10000}").unwrap() < json.find("\u{ffff}").unwrap());
    }

    #[test]
    fn structural_errors_are_typed() {
        assert_eq!(
            parse_frontmatter("a: 1\na: 2").err(),
            Some(FrontmatterError::Structure(StructureError::DuplicateKey(
                "a".into()
            )))
        );
        assert_eq!(
            parse_frontmatter("- a").err(),
            Some(FrontmatterError::NotAMapping)
        );
        assert!(matches!(
            parse_frontmatter("a: [").err(),
            Some(FrontmatterError::Scan(_))
        ));
    }

    #[test]
    fn frontmatter_errors_keep_their_diagnostic_wording() {
        let error = parse_frontmatter("a: 1\na: 2").unwrap_err();
        assert_eq!(
            error.to_string(),
            "invalid YAML frontmatter: duplicated key in mapping: a"
        );
        assert_eq!(
            FrontmatterError::NotAMapping.to_string(),
            "frontmatter must be a YAML mapping"
        );
    }

    #[test]
    fn json_representable_tags_are_accepted() {
        let source = "type: !!str Reference\nn: !!int 3\nitems: !!seq [a]\nmeta: !!map {k: v}";

        assert!(parse_mapping(source).is_ok());
    }

    #[test]
    fn tags_with_no_json_representation_keep_their_spelling_and_are_reported() {
        let parsed =
            parse_frontmatter("type: Note\nblob: !!binary aGk=\ncustom: !thing value").unwrap();
        assert_eq!(parsed.mapping["blob"], "aGk=");
        assert_eq!(parsed.mapping["custom"], "value");
        assert_eq!(parsed.lossy_tags, ["!!binary", "!thing"]);
    }

    #[test]
    fn tagged_collections_keep_their_structure() {
        let parsed = parse_frontmatter("items: !!set {a: null}\npairs: !!omap [a: 1]").unwrap();
        assert_eq!(parsed.mapping["items"], serde_json::json!({"a": null}));
        assert_eq!(parsed.mapping["pairs"], serde_json::json!([{"a": "1"}]));
        assert_eq!(parsed.lossy_tags, ["!!omap", "!!set"]);
    }

    #[test]
    fn json_representable_tags_are_not_reported() {
        let parsed = parse_frontmatter("type: !!str Reference\nn: !!int 3").unwrap();
        assert!(parsed.lossy_tags.is_empty());
    }

    #[test]
    fn canonical_flat_mapping_matches_yaml_parser() {
        let source = "type: Reference\ntitle: Example\ndescription: Plain text\nactive: false\ncreated: 2026-08-28\nnothing: null";

        assert_eq!(
            try_parse_canonical_mapping(source),
            Some(parse_mapping_yaml(source).unwrap())
        );
        assert_eq!(parse_mapping(source), parse_mapping_yaml(source));
    }

    #[test]
    fn out_of_order_mapping_falls_back_without_changing_semantics() {
        let source = "title: Example\ntype: Reference\nactive: false";

        assert!(try_parse_canonical_mapping(source).is_none());
        assert_eq!(parse_mapping(source), parse_mapping_yaml(source));
    }

    #[test]
    fn complex_yaml_falls_back_without_changing_semantics() {
        let source = "type: Reference\nitems:\n  - one\n  - two";

        assert!(try_parse_canonical_mapping(source).is_none());
        assert_eq!(parse_mapping(source), parse_mapping_yaml(source));
    }

    #[test]
    fn comments_and_quoted_scalars_stay_on_yaml_path() {
        for source in [
            "type: Reference # comment",
            "type: 'Reference'",
            "type: Reference\ntitle: Example: subtitle",
        ] {
            assert!(try_parse_canonical_mapping(source).is_none());
            assert_eq!(parse_mapping(source), parse_mapping_yaml(source));
        }
    }

    #[test]
    fn loader_rejects_mismatched_and_empty_collection_ends() {
        use super::{Loader, LoaderState};
        use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser};
        use yaml_rust2::scanner::{Marker, TScalarStyle};

        struct GrabMarker(Option<Marker>);
        impl MarkedEventReceiver for GrabMarker {
            fn on_event(&mut self, _: Event, marker: Marker) {
                if self.0.is_none() {
                    self.0 = Some(marker);
                }
            }
        }
        let mut grab = GrabMarker(None);
        Parser::new_from_str("a: 1").load(&mut grab, false).unwrap();
        let marker = grab.0.unwrap();

        let mut empty = Loader::default();
        empty.on_event(Event::SequenceEnd, marker);
        assert!(matches!(
            empty.state,
            LoaderState::Failed(StructureError::UnexpectedEnd)
        ));

        let mut map_seq = Loader::default();
        map_seq.on_event(Event::MappingStart(0, None), marker);
        map_seq.on_event(Event::SequenceEnd, marker);
        // Subsequent valid events must not clear the sticky Failed state.
        map_seq.on_event(
            Event::Scalar("ignored".into(), TScalarStyle::Plain, 0, None),
            marker,
        );
        assert!(matches!(
            map_seq.state,
            LoaderState::Failed(StructureError::UnexpectedEnd)
        ));

        let mut seq_map = Loader::default();
        seq_map.on_event(Event::SequenceStart(0, None), marker);
        seq_map.on_event(Event::MappingEnd, marker);
        assert!(matches!(
            seq_map.state,
            LoaderState::Failed(StructureError::UnexpectedEnd)
        ));
    }

    #[test]
    fn duplicate_key_fails_immediately_without_overwriting() {
        use super::{Loader, LoaderState};
        use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser};
        use yaml_rust2::scanner::{Marker, TScalarStyle};

        assert!(matches!(
            parse_frontmatter("type: Note\ntype: Other"),
            Err(FrontmatterError::Structure(StructureError::DuplicateKey(ref key))) if key == "type"
        ));

        struct GrabMarker(Option<Marker>);
        impl MarkedEventReceiver for GrabMarker {
            fn on_event(&mut self, _: Event, marker: Marker) {
                if self.0.is_none() {
                    self.0 = Some(marker);
                }
            }
        }
        let mut grab = GrabMarker(None);
        Parser::new_from_str("a: 1").load(&mut grab, false).unwrap();
        let marker = grab.0.unwrap();

        let mut loader = Loader::default();
        for event in [
            Event::MappingStart(0, None),
            Event::Scalar("a".into(), TScalarStyle::Plain, 0, None),
            Event::Scalar("first".into(), TScalarStyle::Plain, 0, None),
            Event::Scalar("a".into(), TScalarStyle::Plain, 0, None),
            Event::Scalar("second".into(), TScalarStyle::Plain, 0, None),
            Event::MappingEnd,
        ] {
            loader.on_event(event, marker);
        }
        assert!(matches!(
            loader.state,
            LoaderState::Failed(StructureError::DuplicateKey(ref key)) if key == "a"
        ));
    }

    #[test]
    fn multiple_yaml_documents_are_rejected() {
        assert!(matches!(
            parse_frontmatter("a: 1\n...\nb: 2"),
            Err(FrontmatterError::MultipleDocuments)
        ));
        assert!(matches!(
            parse_frontmatter("---\na: 1\n---\nb: 2"),
            Err(FrontmatterError::MultipleDocuments)
        ));
    }

    #[test]
    fn merge_keys_allow_explicit_overrides_in_any_order_and_keep_quoted_literal() {
        let merge_first =
            "defaults: &d\n  active: true\n  role: base\nitem:\n  <<: *d\n  active: false\n";
        let override_first =
            "defaults: &d\n  active: true\n  role: base\nitem:\n  active: false\n  <<: *d\n";
        let a = parse_mapping(merge_first).unwrap();
        let b = parse_mapping(override_first).unwrap();
        assert_eq!(a["item"], json!({"active": "false", "role": "base"}));
        assert_eq!(a, b);

        let quoted = parse_mapping("\"<<\": literal\n").unwrap();
        assert_eq!(quoted["<<"], "literal");

        let seq_merge = "a: &a\n  x: 1\nb: &b\n  x: 2\n  y: 3\nout:\n  <<: [*a, *b]\n  y: 9\n";
        assert_eq!(
            parse_mapping(seq_merge).unwrap()["out"],
            json!({"x": "1", "y": "9"})
        );
    }

    #[test]
    fn tagged_plain_scalars_do_not_become_implicit_null() {
        let parsed = parse_frontmatter(
            "a: !!str null\nb: !!str ~\nc: ! null\nd: !custom null\ne: !!null \"\"\nf: null\n",
        )
        .unwrap();
        assert_eq!(parsed.mapping["a"], json!("null"));
        assert_eq!(parsed.mapping["b"], json!("~"));
        assert_eq!(parsed.mapping["c"], json!("null"));
        assert_eq!(parsed.mapping["d"], json!("null"));
        assert_eq!(parsed.mapping["e"], Value::Null);
        assert_eq!(parsed.mapping["f"], Value::Null);
    }

    #[test]
    fn fast_path_rejects_trailing_colon_and_control_characters() {
        for source in [
            "type: Note:",
            "type: a\0b",
            "type: a\rb",
            "type: a\u{85}b",
            "type: a\u{2028}b",
        ] {
            assert!(try_parse_canonical_mapping(source).is_none(), "{source:?}");
            assert_eq!(
                parse_mapping(source),
                parse_mapping_yaml(source),
                "{source:?}"
            );
        }
    }
}
