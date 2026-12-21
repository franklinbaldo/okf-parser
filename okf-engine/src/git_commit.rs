//! Subject-first OKF commit messages: parse, validate and format.
//!
//! A commit message is a concept whose subject line is its `title`. An
//! optional envelope after the subject carries authored metadata:
//!
//! ```text
//! Subject
//!
//! --- okf
//! type: Change
//! ---
//!
//! Body
//! ```
//!
//! Without an envelope the message is a plain `Commit`. The metadata is
//! read with the same strict YAML as a concept's frontmatter.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::engine::{parse_strict_frontmatter, parsed_value_digest, source_digest};
use crate::yaml::canonical_json;

const ENVELOPE: &str = "--- okf";
const DEFAULT_TYPE: &str = "Commit";
const RESERVED_KEYS: [&str; 17] = [
    "title",
    "source_kind",
    "repository_identity",
    "object_format",
    "object_type",
    "oid",
    "commit_oid",
    "tree_oid",
    "parent_oids",
    "parents",
    "author",
    "committer",
    "refs",
    "source_digest",
    "parsed_digest",
    "diagnostics",
    "provenance",
];

/// A structural error in a commit message, with a stable code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommitMessageError {
    pub code: &'static str,
    pub message: String,
    /// The 1-based source line the error points at, when there is one.
    pub line: Option<usize>,
}

impl CommitMessageError {
    fn new(code: &'static str, message: impl Into<String>, line: Option<usize>) -> Self {
        Self {
            code,
            message: message.into(),
            line,
        }
    }
}

impl fmt::Display for CommitMessageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CommitMessageError {}

/// The canonical projection of one commit message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommitMessage {
    pub subject: String,
    pub authored_metadata: Map<String, Value>,
    pub effective_frontmatter: Map<String, Value>,
    pub body: String,
    pub has_envelope: bool,
    pub source_digest: String,
    pub parsed_digest: String,
}

/// What follows the subject line of a commit message.
enum AfterSubject<'a> {
    End,
    Envelope { start_line: usize, rest: &'a str },
    PlainBody(&'a str),
}

impl<'a> AfterSubject<'a> {
    fn from_remainder(remainder: Option<&'a str>) -> Self {
        let Some(remainder) = remainder else {
            return Self::End;
        };
        let (start_line, candidate) = match remainder.strip_prefix('\n') {
            Some(after_blank) => (3, after_blank),
            None => (2, remainder),
        };
        if candidate == ENVELOPE || candidate.starts_with("--- okf\n") {
            Self::Envelope {
                start_line,
                rest: candidate,
            }
        } else if candidate.is_empty() {
            Self::End
        } else {
            Self::PlainBody(candidate)
        }
    }
}

/// Split the envelope after `--- okf`: its metadata block, the text after
/// the closing `---`, and the closing line's number.
fn closing_delimiter(
    envelope: &str,
    start_line: usize,
) -> Result<(&str, &str, usize), CommitMessageError> {
    let mut lines = envelope.split_inclusive('\n');
    let first = lines
        .next()
        .expect("AfterSubject::Envelope always begins with ENVELOPE");
    let mut offset = first.len();
    for (index, line) in lines.enumerate() {
        if line.strip_suffix('\n').unwrap_or(line) == "---" {
            let metadata = &envelope[first.len()..offset];
            let after = &envelope[offset + line.len()..];
            return Ok((
                metadata.strip_suffix('\n').unwrap_or(metadata),
                after,
                start_line + 1 + index,
            ));
        }
        offset += line.len();
    }
    Err(CommitMessageError::new(
        "GIT_MESSAGE_UNTERMINATED_ENVELOPE",
        "structured commit metadata has no closing '---' delimiter",
        Some(start_line),
    ))
}

fn metadata(block: &str) -> Result<Map<String, Value>, CommitMessageError> {
    parse_strict_frontmatter(block)
        .map_err(|error| CommitMessageError::new("GIT_MESSAGE_YAML", error.to_string(), None))
}

fn effective_type(
    metadata: &Map<String, Value>,
    envelope_line: usize,
) -> Result<String, CommitMessageError> {
    let reserved: Vec<&str> = RESERVED_KEYS
        .iter()
        .copied()
        .filter(|key| metadata.contains_key(*key))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    if !reserved.is_empty() {
        return Err(CommitMessageError::new(
            "GIT_MESSAGE_RESERVED_KEY",
            format!(
                "commit metadata uses adapter-owned key(s): {}",
                reserved.join(", ")
            ),
            Some(envelope_line),
        ));
    }
    match metadata.get("type") {
        None => Ok(DEFAULT_TYPE.to_owned()),
        Some(Value::String(kind)) if !kind.trim().is_empty() => Ok(kind.trim().to_owned()),
        Some(_) => Err(CommitMessageError::new(
            "GIT_MESSAGE_TYPE",
            "commit metadata type must be a non-empty string",
            Some(envelope_line),
        )),
    }
}

enum ParsedBody {
    Plain(String),
    Structured {
        start_line: usize,
        authored: Map<String, Value>,
        body: String,
    },
}

/// Parse a commit message into its effective OKF projection.
pub fn parse(source: &str) -> Result<CommitMessage, CommitMessageError> {
    let exact_digest = source_digest(source);
    let normalized = source.replace("\r\n", "\n").replace('\r', "\n");
    let normalized = normalized.strip_prefix('\u{feff}').unwrap_or(&normalized);
    let (subject, remainder) = match normalized.split_once('\n') {
        Some((subject, remainder)) => (subject, Some(remainder)),
        None => (normalized, None),
    };
    if subject.trim().is_empty() {
        return Err(CommitMessageError::new(
            "GIT_MESSAGE_EMPTY_SUBJECT",
            "commit subject must be non-empty",
            Some(1),
        ));
    }
    let parsed_body = match AfterSubject::from_remainder(remainder) {
        AfterSubject::End => ParsedBody::Plain(String::new()),
        AfterSubject::PlainBody(body) => ParsedBody::Plain(body.to_owned()),
        AfterSubject::Envelope { start_line, rest } => {
            let (block, after, closing_line) = closing_delimiter(rest, start_line)?;
            if !after.is_empty() && !after.starts_with('\n') {
                return Err(CommitMessageError::new(
                    "GIT_MESSAGE_BODY_SEPARATOR",
                    "structured commit metadata must be followed by a blank line before the body",
                    Some(closing_line + 1),
                ));
            }
            let body = after.strip_prefix('\n').unwrap_or_default();
            if body.lines().any(|line| line == ENVELOPE) {
                return Err(CommitMessageError::new(
                    "GIT_MESSAGE_DUPLICATE_ENVELOPE",
                    "commit message contains more than one OKF envelope",
                    None,
                ));
            }
            ParsedBody::Structured {
                start_line,
                authored: metadata(block)?,
                body: body.to_owned(),
            }
        }
    };

    let (has_envelope, kind, authored, body) = match parsed_body {
        ParsedBody::Plain(body) => (false, DEFAULT_TYPE.to_owned(), Map::new(), body),
        ParsedBody::Structured {
            start_line,
            authored,
            body,
        } => {
            let kind = effective_type(&authored, start_line)?;
            (true, kind, authored, body)
        }
    };
    let mut effective = authored.clone();
    effective.insert("type".to_owned(), Value::String(kind));
    effective.insert("title".to_owned(), Value::String(subject.to_owned()));
    let parsed_digest = parsed_value_digest(&effective, &body);
    Ok(CommitMessage {
        subject: subject.to_owned(),
        authored_metadata: authored,
        effective_frontmatter: effective,
        body,
        has_envelope,
        source_digest: exact_digest,
        parsed_digest,
    })
}

/// Parse, and with `require_envelope`, refuse a plain legacy message.
pub fn validate(source: &str, require_envelope: bool) -> Result<CommitMessage, CommitMessageError> {
    let parsed = parse(source)?;
    if require_envelope && !parsed.has_envelope {
        return Err(CommitMessageError::new(
            "GIT_MESSAGE_ENVELOPE_REQUIRED",
            "repository policy requires an OKF commit envelope",
            Some(3),
        ));
    }
    Ok(parsed)
}

/// The fields formatting reads: the authored parts of a message.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Authored {
    pub subject: String,
    pub authored_metadata: Map<String, Value>,
    pub body: String,
    pub has_envelope: bool,
}

fn validate_failsafe_value(value: &Value, line: usize) -> Result<(), CommitMessageError> {
    match value {
        Value::Null | Value::String(_) => Ok(()),
        Value::Array(items) => {
            for item in items {
                validate_failsafe_value(item, line)?;
            }
            Ok(())
        }
        Value::Object(entries) => {
            for entry in entries.values() {
                validate_failsafe_value(entry, line)?;
            }
            Ok(())
        }
        Value::Bool(_) | Value::Number(_) => Err(CommitMessageError::new(
            "GIT_MESSAGE_YAML",
            "commit metadata values must be strings, null, lists, or mappings",
            Some(line),
        )),
    }
}

enum CommitEnvelope<'a> {
    Plain,
    Present(&'a Map<String, Value>),
}

impl<'a> CommitEnvelope<'a> {
    fn validate(message: &'a Authored) -> Result<Self, CommitMessageError> {
        match (message.has_envelope, message.authored_metadata.is_empty()) {
            (false, true) => Ok(Self::Plain),
            (true, _) => Ok(Self::Present(&message.authored_metadata)),
            (false, false) => Err(CommitMessageError::new(
                "GIT_MESSAGE_ENVELOPE",
                "authored metadata requires an OKF commit envelope",
                None,
            )),
        }
    }

    fn render(self, subject: &str, body: &str) -> String {
        let with_body = |head: String| {
            if body.is_empty() {
                head
            } else {
                format!("{head}\n\n{body}")
            }
        };
        match self {
            Self::Plain => with_body(subject.to_owned()),
            Self::Present(authored_metadata) => {
                let mut keys: Vec<&String> = authored_metadata.keys().collect();
                keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
                let mut block = format!("{ENVELOPE}\n");
                for key in keys {
                    block.push_str(&canonical_json(&Value::String(key.clone())));
                    block.push_str(": ");
                    block.push_str(&canonical_json(&authored_metadata[key]));
                    block.push('\n');
                }
                block.push_str("---");
                with_body(format!("{subject}\n\n{block}"))
            }
        }
    }
}

/// Validate and format a message idempotently, rejecting invalid subjects,
/// reserved or invalid metadata, duplicate envelopes, plain bodies opening
/// with `--- okf`, and inconsistent `has_envelope: false` with metadata.
pub fn try_format(message: &Authored) -> Result<String, CommitMessageError> {
    if message
        .subject
        .strip_prefix('\u{feff}')
        .unwrap_or(&message.subject)
        .trim()
        .is_empty()
    {
        return Err(CommitMessageError::new(
            "GIT_MESSAGE_EMPTY_SUBJECT",
            "commit subject must be non-empty",
            Some(1),
        ));
    }
    if message.subject.starts_with('\u{feff}') {
        return Err(CommitMessageError::new(
            "GIT_MESSAGE_SUBJECT_BOM",
            "commit subject must not start with a UTF-8 BOM",
            Some(1),
        ));
    }
    if message.subject.contains('\n') || message.subject.contains('\r') {
        return Err(CommitMessageError::new(
            "GIT_MESSAGE_SUBJECT_MULTILINE",
            "commit subject must be a single line",
            Some(1),
        ));
    }
    let envelope = CommitEnvelope::validate(message)?;
    let normalized_body = message.body.replace("\r\n", "\n").replace('\r', "\n");
    match envelope {
        CommitEnvelope::Present(authored) => {
            for value in authored.values() {
                validate_failsafe_value(value, 3)?;
            }
            effective_type(authored, 3)?;
            if normalized_body.lines().any(|line| line == ENVELOPE) {
                return Err(CommitMessageError::new(
                    "GIT_MESSAGE_DUPLICATE_ENVELOPE",
                    "commit message contains more than one OKF envelope",
                    None,
                ));
            }
        }
        CommitEnvelope::Plain => {
            if normalized_body == ENVELOPE || normalized_body.starts_with("--- okf\n") {
                return Err(CommitMessageError::new(
                    "GIT_MESSAGE_ENVELOPE",
                    "plain commit body must not open with '--- okf'",
                    None,
                ));
            }
        }
    }
    Ok(envelope.render(&message.subject, &message.body))
}

/// Format a message idempotently: metadata as one canonical JSON pair per
/// line in UTF-16 key order, which is also valid YAML.
pub fn format(message: &Authored) -> String {
    let envelope = CommitEnvelope::validate(message)
        .unwrap_or(CommitEnvelope::Present(&message.authored_metadata));
    envelope.render(&message.subject, &message.body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corpus() -> Value {
        serde_json::from_str(include_str!("../../conformance/git-commit-messages.json")).unwrap()
    }

    #[test]
    fn valid_vectors_parse_and_format_idempotently() {
        for case in corpus()["valid"].as_array().unwrap() {
            let source = case["source"].as_str().unwrap();
            let parsed = parse(source).unwrap_or_else(|error| panic!("{source:?}: {error}"));
            assert_eq!(parsed.subject, case["subject"].as_str().unwrap());
            assert_eq!(
                Value::Object(parsed.authored_metadata.clone()),
                case["authored_metadata"]
            );
            assert_eq!(
                Value::Object(parsed.effective_frontmatter.clone()),
                case["effective_frontmatter"]
            );
            assert_eq!(parsed.body, case["body"].as_str().unwrap());
            assert_eq!(parsed.has_envelope, case["has_envelope"].as_bool().unwrap());
            assert_eq!(
                parsed.source_digest,
                case["source_digest"].as_str().unwrap()
            );
            assert_eq!(
                parsed.parsed_digest,
                case["parsed_digest"].as_str().unwrap()
            );

            let authored = Authored {
                subject: parsed.subject.clone(),
                authored_metadata: parsed.authored_metadata.clone(),
                body: parsed.body.clone(),
                has_envelope: parsed.has_envelope,
            };
            let formatted = format(&authored);
            assert_eq!(formatted, case["formatted"].as_str().unwrap(), "{source:?}");
            let reparsed = parse(&formatted).unwrap();
            assert_eq!(reparsed.effective_frontmatter, parsed.effective_frontmatter);
            assert_eq!(reparsed.body, parsed.body);
        }
    }

    #[test]
    fn invalid_vectors_fail_with_their_code() {
        for case in corpus()["invalid"].as_array().unwrap() {
            let source = case["source"].as_str().unwrap();
            let error = parse(source).expect_err(source);
            assert_eq!(error.code, case["code"].as_str().unwrap(), "{source:?}");
        }
    }

    #[test]
    fn policy_can_require_an_envelope() {
        let source = "Legacy commit\n\nStill readable.";
        assert!(!parse(source).unwrap().has_envelope);
        assert_eq!(
            validate(source, true).unwrap_err().code,
            "GIT_MESSAGE_ENVELOPE_REQUIRED"
        );
    }

    #[test]
    fn envelope_errors_report_accurate_line_numbers_without_blank_separator() {
        let unterminated = parse("Subject\n--- okf\ntype: Change\n").unwrap_err();
        assert_eq!(unterminated.code, "GIT_MESSAGE_UNTERMINATED_ENVELOPE");
        assert_eq!(unterminated.line, Some(2));

        let bad_type = parse("Subject\n--- okf\ntype: [a]\n---\n").unwrap_err();
        assert_eq!(bad_type.code, "GIT_MESSAGE_TYPE");
        assert_eq!(bad_type.line, Some(2));

        let reserved = parse("Subject\n--- okf\ntitle: Override\n---\n").unwrap_err();
        assert_eq!(reserved.code, "GIT_MESSAGE_RESERVED_KEY");
        assert_eq!(reserved.line, Some(2));

        let no_body_sep = parse("Subject\n--- okf\ntype: Change\n---\nBody\n").unwrap_err();
        assert_eq!(no_body_sep.code, "GIT_MESSAGE_BODY_SEPARATOR");
        assert_eq!(no_body_sep.line, Some(5));
    }

    #[test]
    fn try_format_rejects_metadata_without_envelope_while_format_preserves_it() {
        let mut authored_metadata = Map::new();
        authored_metadata.insert("type".into(), Value::String("Change".into()));
        let authored = Authored {
            subject: "Subject".into(),
            authored_metadata: authored_metadata.clone(),
            body: "Body".into(),
            has_envelope: false,
        };

        let error = try_format(&authored).unwrap_err();
        assert_eq!(error.code, "GIT_MESSAGE_ENVELOPE");

        let rendered = format(&authored);
        let reparsed = parse(&rendered).unwrap();
        assert!(reparsed.has_envelope);
        assert_eq!(reparsed.authored_metadata, authored_metadata);
        assert_eq!(reparsed.body, "Body");
    }

    #[test]
    fn trailing_space_delimiter_cannot_truncate_envelope_or_bypass_validation() {
        let forged = "Subject\n\n--- okf\ntype: Change\n--- \ntitle: FORGED\nbad: [\n---\n";
        let err = parse(forged).unwrap_err();
        assert_eq!(err.code, "GIT_MESSAGE_YAML");

        let forged_reserved = "Subject\n\n--- okf\ntype: Change\n--- \ntitle: FORGED\n---\n";
        let err = parse(forged_reserved).unwrap_err();
        assert_eq!(err.code, "GIT_MESSAGE_YAML");
        assert!(err.message.contains("multiple documents"), "{err:?}");

        let multiline =
            "Subject\n\n--- okf\ntype: Change\nnote: |\n  line1\n  --- \n  line2\n---\n";
        let parsed = parse(multiline).unwrap();
        assert_eq!(
            parsed.authored_metadata["note"].as_str(),
            Some("line1\n--- \nline2\n")
        );
    }

    #[test]
    fn try_format_enforces_subject_metadata_and_body_invariants() {
        let base =
            |subject: &str, meta: Map<String, Value>, body: &str, has_envelope: bool| Authored {
                subject: subject.into(),
                authored_metadata: meta,
                body: body.into(),
                has_envelope,
            };

        assert_eq!(
            try_format(&base("   ", Map::new(), "", false))
                .unwrap_err()
                .code,
            "GIT_MESSAGE_EMPTY_SUBJECT"
        );
        assert_eq!(
            try_format(&base("Line 1\nLine 2", Map::new(), "", false))
                .unwrap_err()
                .code,
            "GIT_MESSAGE_SUBJECT_MULTILINE"
        );
        assert_eq!(
            try_format(&base("Line 1\rLine 2", Map::new(), "", false))
                .unwrap_err()
                .code,
            "GIT_MESSAGE_SUBJECT_MULTILINE"
        );

        let mut reserved = Map::new();
        reserved.insert("title".into(), Value::String("Shadow".into()));
        assert_eq!(
            try_format(&base("Subject", reserved, "", true))
                .unwrap_err()
                .code,
            "GIT_MESSAGE_RESERVED_KEY"
        );

        let mut bad_type = Map::new();
        bad_type.insert("type".into(), Value::String("   ".into()));
        assert_eq!(
            try_format(&base("Subject", bad_type, "", true))
                .unwrap_err()
                .code,
            "GIT_MESSAGE_TYPE"
        );

        assert_eq!(
            try_format(&base(
                "Subject",
                Map::new(),
                "text\n--- okf\ntype: Change",
                true
            ))
            .unwrap_err()
            .code,
            "GIT_MESSAGE_DUPLICATE_ENVELOPE"
        );

        assert_eq!(
            try_format(&base(
                "Subject",
                Map::new(),
                "--- okf\ntype: Change\n---",
                false
            ))
            .unwrap_err()
            .code,
            "GIT_MESSAGE_ENVELOPE"
        );
        assert_eq!(
            try_format(&base("Subject", Map::new(), "--- okf", false))
                .unwrap_err()
                .code,
            "GIT_MESSAGE_ENVELOPE"
        );
        assert_eq!(
            try_format(&base("Subject", Map::new(), "--- okf\rx", false))
                .unwrap_err()
                .code,
            "GIT_MESSAGE_ENVELOPE"
        );
        assert_eq!(
            try_format(&base("Subject", Map::new(), "text\r--- okf\rnext", true))
                .unwrap_err()
                .code,
            "GIT_MESSAGE_DUPLICATE_ENVELOPE"
        );
        assert_eq!(
            try_format(&base("\u{feff}", Map::new(), "", false))
                .unwrap_err()
                .code,
            "GIT_MESSAGE_EMPTY_SUBJECT"
        );
        assert_eq!(
            try_format(&base("\u{feff}Hello", Map::new(), "", false))
                .unwrap_err()
                .code,
            "GIT_MESSAGE_SUBJECT_BOM"
        );

        for bad_value in [
            serde_json::json!(1),
            serde_json::json!(true),
            serde_json::json!([1]),
        ] {
            let mut meta = Map::new();
            meta.insert("type".into(), Value::String("Change".into()));
            meta.insert("bad".into(), bad_value);
            assert_eq!(
                try_format(&base("Subject", meta, "", true))
                    .unwrap_err()
                    .code,
                "GIT_MESSAGE_YAML"
            );
        }

        let extra_field = serde_json::json!({
            "subject": "Subject",
            "authored_metadata": {},
            "body": "",
            "has_envelope": false,
            "extra": 1
        });
        assert!(serde_json::from_value::<Authored>(extra_field).is_err());
    }
}
