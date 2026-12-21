//! `okf-parser import`: every row of a DuckDB-readable source becomes one
//! concept document, `<type slug>/<id slug>.md`.
//!
//! A dry run reports what would be created and a `preview_token` bound to the
//! source rows and to the state of every destination; a write that passes
//! the token back fails closed if either changed. Existing destinations are
//! skipped, compared (`verify-identical`: the same parsed document is a
//! match, any other a conflict that blocks the whole import) or, with
//! `overwrite`, replaced.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use okf_engine::frontmatter::{RenderError, render_document};
use okf_engine::parsed_digest;
use okf_engine::specs::type_slug;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::source::{SourceError, SourceRows, read_source};

/// What to do with a destination that already exists (legacy compatibility input).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConflictPolicy {
    /// Leave it and report it in `skipped_existing`.
    #[default]
    Skip,
    /// Match it against the row: the same parsed document is fine, any
    /// other blocks the import.
    VerifyIdentical,
}

/// How an import handles an existing regular-file destination.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExistingPolicy {
    #[default]
    Skip,
    VerifyIdentical,
    Overwrite,
}

/// Whether an import only previews or commits changes to disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportMode<'a> {
    Preview,
    Commit {
        expected_preview_token: Option<&'a str>,
    },
}

/// Validated typed import request.
#[derive(Debug, Clone, Copy)]
pub struct TypedImportRequest<'a> {
    pub source: &'a str,
    pub root: &'a Path,
    pub concept_type: &'a str,
    pub id_column: Option<&'a str>,
    pub existing: ExistingPolicy,
    pub mode: ImportMode<'a>,
}

/// One import (compatibility wire/API request for `rust-core`).
#[derive(Debug, Clone, Copy)]
pub struct ImportRequest<'a> {
    pub source: &'a str,
    pub root: &'a Path,
    pub concept_type: &'a str,
    pub id_column: Option<&'a str>,
    pub write: bool,
    pub overwrite: bool,
    pub on_conflict: ConflictPolicy,
    pub expected_preview_token: Option<&'a str>,
}

impl<'a> TryFrom<&ImportRequest<'a>> for TypedImportRequest<'a> {
    type Error = ImportError;

    fn try_from(request: &ImportRequest<'a>) -> Result<Self, Self::Error> {
        let existing = match (request.overwrite, request.on_conflict) {
            (true, ConflictPolicy::VerifyIdentical) => {
                return Err(ImportError::OverwriteAndVerify);
            }
            (true, ConflictPolicy::Skip) => ExistingPolicy::Overwrite,
            (false, ConflictPolicy::Skip) => ExistingPolicy::Skip,
            (false, ConflictPolicy::VerifyIdentical) => ExistingPolicy::VerifyIdentical,
        };
        let mode = match (request.write, request.expected_preview_token) {
            (false, Some(_)) => return Err(ImportError::PreviewTokenWithoutWrite),
            (false, None) => ImportMode::Preview,
            (true, expected_preview_token) => ImportMode::Commit {
                expected_preview_token,
            },
        };
        Ok(Self {
            source: request.source,
            root: request.root,
            concept_type: request.concept_type,
            id_column: request.id_column,
            existing,
            mode,
        })
    }
}

/// Typed outcome of an import operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportOutcome {
    BlockedDuplicates {
        duplicate_ids: Vec<String>,
        preview_token: String,
    },
    BlockedConflicts {
        would_create: Vec<String>,
        skipped_existing: Vec<String>,
        matched_existing: Vec<String>,
        conflicting_existing: Vec<String>,
        preview_token: String,
    },
    Previewed {
        would_create: Vec<String>,
        skipped_existing: Vec<String>,
        matched_existing: Vec<String>,
        preview_token: String,
    },
    Written {
        created: Vec<String>,
        skipped_existing: Vec<String>,
        matched_existing: Vec<String>,
        preview_token: String,
    },
}

/// What an import found and did. Paths are bundle-relative.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ImportReport {
    pub created: Vec<String>,
    pub would_create: Vec<String>,
    pub skipped_existing: Vec<String>,
    pub matched_existing: Vec<String>,
    pub conflicting_existing: Vec<String>,
    /// Id slugs more than one row derives: nothing is imported.
    pub duplicate_ids: Vec<String>,
    pub preview_token: String,
    pub written: bool,
}

impl From<ImportOutcome> for ImportReport {
    fn from(outcome: ImportOutcome) -> Self {
        match outcome {
            ImportOutcome::BlockedDuplicates {
                duplicate_ids,
                preview_token,
            } => Self {
                duplicate_ids,
                preview_token,
                ..Self::default()
            },
            ImportOutcome::BlockedConflicts {
                would_create,
                skipped_existing,
                matched_existing,
                conflicting_existing,
                preview_token,
            } => Self {
                would_create,
                skipped_existing,
                matched_existing,
                conflicting_existing,
                preview_token,
                ..Self::default()
            },
            ImportOutcome::Previewed {
                would_create,
                skipped_existing,
                matched_existing,
                preview_token,
            } => Self {
                would_create,
                skipped_existing,
                matched_existing,
                preview_token,
                ..Self::default()
            },
            ImportOutcome::Written {
                created,
                skipped_existing,
                matched_existing,
                preview_token,
            } => Self {
                created,
                skipped_existing,
                matched_existing,
                preview_token,
                written: true,
                ..Self::default()
            },
        }
    }
}

impl ImportReport {
    /// Whether the import is blocked by duplicate ids or conflicts.
    pub fn blocked(&self) -> bool {
        !self.duplicate_ids.is_empty() || !self.conflicting_existing.is_empty()
    }
}

/// An import that could not be planned or written.
#[derive(Debug)]
pub enum ImportError {
    /// `overwrite` and `verify-identical` contradict each other.
    OverwriteAndVerify,
    /// `expected_preview_token` requires commit mode (`write = true`).
    PreviewTokenWithoutWrite,
    Source(SourceError),
    /// The source has a `type` column, which would fight `--type`.
    ReservedTypeColumn,
    UnknownIdColumn {
        column: String,
        columns: Vec<String>,
    },
    MissingId {
        row: usize,
        column: String,
    },
    /// A destination exists in a non-writable state (directory, symlink, or unreadable).
    InvalidDestination {
        path: PathBuf,
        reason: String,
    },
    /// The destinations or the source changed since the preview.
    StalePreview,
    Render(RenderError),
    Write {
        path: PathBuf,
        error: io::Error,
    },
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OverwriteAndVerify => {
                f.write_str("overwrite and on_conflict='verify-identical' are mutually exclusive")
            }
            Self::PreviewTokenWithoutWrite => {
                f.write_str("expected_preview_token requires write=true")
            }
            Self::Source(error) => error.fmt(f),
            Self::ReservedTypeColumn => {
                f.write_str("source column 'type' is reserved; use --type to set concept identity")
            }
            Self::UnknownIdColumn { column, columns } => write!(
                f,
                "id column {column:?} is not a column of the source: {}",
                columns.join(", ")
            ),
            Self::MissingId { row, column } => {
                write!(f, "row {row} has no value in id column {column:?}")
            }
            Self::InvalidDestination { path, reason } => {
                write!(f, "invalid destination {}: {reason}", path.display())
            }
            Self::StalePreview => {
                f.write_str("import preview is stale; rerun preview before committing")
            }
            Self::Render(error) => error.fmt(f),
            Self::Write { path, error } => write!(f, "could not write {}: {error}", path.display()),
        }
    }
}

impl std::error::Error for ImportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Source(error) => Some(error),
            Self::Render(error) => Some(error),
            Self::Write { error, .. } => Some(error),
            _ => None,
        }
    }
}

impl ImportError {
    /// Whether the caller's request, not the environment, is at fault.
    pub fn is_request(&self) -> bool {
        !matches!(self, Self::Write { .. } | Self::Render(_))
    }
}

/// Plan, and with `write` perform, one import.
pub fn import_source(request: &ImportRequest<'_>) -> Result<ImportReport, ImportError> {
    let typed = TypedImportRequest::try_from(request)?;
    import_typed(&typed).map(ImportReport::from)
}

/// Typed import entry point returning [`ImportOutcome`].
pub fn import_typed(request: &TypedImportRequest<'_>) -> Result<ImportOutcome, ImportError> {
    let source = read_source(request.source).map_err(ImportError::Source)?;
    let columns: Vec<String> = source.columns.iter().map(|c| c.name.clone()).collect();
    if columns.iter().any(|column| column == "type") {
        return Err(ImportError::ReservedTypeColumn);
    }
    let (plan, duplicate_ids) = plan(request.concept_type, request.id_column, &columns, &source)?;
    let mut destinations: BTreeMap<&str, DestinationState> = BTreeMap::new();
    for (relative, _) in &plan {
        destinations.insert(
            relative.as_str(),
            inspect_destination(&request.root.join(relative)),
        );
    }
    let preview_token = preview_token(request, &columns, &source, &destinations);
    if let ImportMode::Commit {
        expected_preview_token: Some(expected),
    } = request.mode
        && expected != preview_token
    {
        return Err(ImportError::StalePreview);
    }
    if !duplicate_ids.is_empty() {
        return Ok(ImportOutcome::BlockedDuplicates {
            duplicate_ids,
            preview_token,
        });
    }

    let mut skipped_existing = Vec::new();
    let mut matched_existing = Vec::new();
    let mut conflicting_existing = Vec::new();
    let mut to_write: Vec<PlannedWrite> = Vec::new();
    let inspected_rows: Vec<(&str, Row<'_>, DestinationState)> = plan
        .iter()
        .map(|(relative, row)| {
            let state = destinations
                .remove(relative.as_str())
                .expect("every planned destination was inspected once");
            (relative.as_str(), *row, state)
        })
        .collect();
    for (relative, row, state) in inspected_rows {
        let candidate = render(request.concept_type, &columns, row)?;
        let destination = request.root.join(relative);
        match (state, request.existing) {
            (DestinationState::Absent, _) => to_write.push(PlannedWrite {
                relative: relative.to_owned(),
                destination,
                candidate,
                disposition: WriteDisposition::CreateNew,
            }),
            (DestinationState::File { bytes, .. }, ExistingPolicy::Overwrite) => {
                to_write.push(PlannedWrite {
                    relative: relative.to_owned(),
                    destination,
                    candidate,
                    disposition: WriteDisposition::Overwrite { backup: bytes },
                });
            }
            (DestinationState::File { .. }, ExistingPolicy::Skip) => {
                skipped_existing.push(relative.to_owned());
            }
            (DestinationState::File { bytes, .. }, ExistingPolicy::VerifyIdentical) => {
                if same_document_bytes(&bytes, &candidate) {
                    matched_existing.push(relative.to_owned());
                } else {
                    conflicting_existing.push(relative.to_owned());
                }
            }
            (DestinationState::Symlink { target }, _) => {
                return Err(ImportError::InvalidDestination {
                    path: destination,
                    reason: format!("destination is a symlink (target: {target:?})"),
                });
            }
            (DestinationState::Other, _) => {
                return Err(ImportError::InvalidDestination {
                    path: destination,
                    reason: "destination exists and is not a regular file".to_owned(),
                });
            }
            (DestinationState::Unreadable { error }, _) => {
                return Err(ImportError::InvalidDestination {
                    path: destination,
                    reason: format!("destination could not be read: {error}"),
                });
            }
        }
    }
    skipped_existing.sort();
    matched_existing.sort();
    conflicting_existing.sort();
    let mut planned: Vec<String> = to_write
        .iter()
        .map(|entry| entry.relative.clone())
        .collect();
    planned.sort();
    if !conflicting_existing.is_empty() {
        return Ok(ImportOutcome::BlockedConflicts {
            would_create: planned,
            skipped_existing,
            matched_existing,
            conflicting_existing,
            preview_token,
        });
    }
    if matches!(request.mode, ImportMode::Preview) {
        return Ok(ImportOutcome::Previewed {
            would_create: planned,
            skipped_existing,
            matched_existing,
            preview_token,
        });
    }
    commit_writes(request.root, to_write, write_new_exclusive, |from, to| {
        fs::rename(from, to)
    })?;
    Ok(ImportOutcome::Written {
        created: planned,
        skipped_existing,
        matched_existing,
        preview_token,
    })
}

type Row<'a> = &'a [Option<Value>];

/// Each row's bundle-relative destination, in source order.
type Plan<'a> = Vec<(String, Row<'a>)>;

/// Each row's destination, in source order, and the id slugs that repeat.
fn plan<'a>(
    concept_type: &str,
    id_column: Option<&str>,
    columns: &[String],
    source: &'a SourceRows,
) -> Result<(Plan<'a>, Vec<String>), ImportError> {
    let id_index = match id_column {
        None => None,
        Some(column) => Some(columns.iter().position(|c| c == column).ok_or_else(|| {
            ImportError::UnknownIdColumn {
                column: column.to_owned(),
                columns: columns.to_vec(),
            }
        })?),
    };
    let type_dir = match type_slug(concept_type) {
        slug if slug.is_empty() => "concept".to_owned(),
        slug => slug,
    };
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut plan = Vec::with_capacity(source.rows.len());
    for (index, row) in source.rows.iter().enumerate() {
        let concept_id = match id_index {
            None => format!("{index:06}"),
            Some(position) => match row[position].as_ref() {
                Some(value) => {
                    let id = source_scalar_text(value);
                    if id.trim().is_empty() {
                        return Err(ImportError::MissingId {
                            row: index,
                            column: columns[position].clone(),
                        });
                    }
                    id
                }
                None => {
                    return Err(ImportError::MissingId {
                        row: index,
                        column: columns[position].clone(),
                    });
                }
            },
        };
        let id_slug = match type_slug(&concept_id) {
            slug if slug.is_empty() => format!("row-{index:06}"),
            slug => slug,
        };
        *seen.entry(id_slug.clone()).or_default() += 1;
        plan.push((format!("{type_dir}/{id_slug}.md"), row.as_slice()));
    }
    let duplicates = seen
        .into_iter()
        .filter(|(_, count)| *count > 1)
        .map(|(slug, _)| slug)
        .collect();
    Ok((plan, duplicates))
}

fn source_scalar_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        Value::Null => String::new(),
        Value::Array(_) | Value::Object(_) => value.to_string(),
    }
}

/// Preserve collection shape while keeping the OKF scalar contract: every
/// number/boolean leaf is stored as its authored string spelling.
fn okf_value(value: &Value) -> Value {
    match value {
        Value::Bool(_) | Value::Number(_) => Value::String(source_scalar_text(value)),
        Value::Array(items) => Value::Array(items.iter().map(okf_value).collect()),
        Value::Object(mapping) => Value::Object(
            mapping
                .iter()
                .map(|(key, value)| (key.clone(), okf_value(value)))
                .collect(),
        ),
        Value::Null | Value::String(_) => value.clone(),
    }
}

/// The row's document: `type`, then every non-null column, preserving list
/// and struct shape while normalizing scalar leaves to OKF strings.
fn render(concept_type: &str, columns: &[String], row: Row<'_>) -> Result<String, ImportError> {
    let mut frontmatter = Map::new();
    frontmatter.insert("type".to_owned(), Value::String(concept_type.to_owned()));
    for (column, value) in columns.iter().zip(row) {
        if let Some(value) = value {
            frontmatter.insert(column.clone(), okf_value(value));
        }
    }
    render_document(&frontmatter, "").map_err(ImportError::Render)
}

/// Compare parsed documents, not incidental YAML spelling.
fn same_document_bytes(existing_bytes: &[u8], candidate: &str) -> bool {
    let Ok(existing) = std::str::from_utf8(existing_bytes) else {
        return false;
    };
    match (parsed_digest(existing), parsed_digest(candidate)) {
        (Some(existing), Some(intended)) => existing == intended,
        _ => false,
    }
}

/// What must stay unchanged between a preview and its write, and what decides
/// write planning.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum DestinationState {
    Absent,
    File {
        sha256: String,
        #[serde(skip)]
        bytes: Vec<u8>,
    },
    Symlink {
        target: String,
    },
    Unreadable {
        #[serde(skip)]
        error: String,
    },
    Other,
}

fn inspect_destination(destination: &Path) -> DestinationState {
    let meta = match fs::symlink_metadata(destination) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return DestinationState::Absent,
        Err(error) => {
            return DestinationState::Unreadable {
                error: error.to_string(),
            };
        }
    };
    if meta.file_type().is_symlink() {
        let target = fs::read_link(destination)
            .map_or_else(|_| String::new(), |p| p.to_string_lossy().into_owned());
        return DestinationState::Symlink { target };
    }
    if meta.file_type().is_file() {
        return match fs::read(destination) {
            Ok(bytes) => DestinationState::File {
                sha256: format!("{:x}", Sha256::digest(&bytes)),
                bytes,
            },
            Err(error) => DestinationState::Unreadable {
                error: error.to_string(),
            },
        };
    }
    DestinationState::Other
}

fn preview_token(
    request: &TypedImportRequest<'_>,
    columns: &[String],
    source: &SourceRows,
    destinations: &BTreeMap<&str, DestinationState>,
) -> String {
    let (overwrite, on_conflict) = match request.existing {
        ExistingPolicy::Skip => (false, ConflictPolicy::Skip),
        ExistingPolicy::VerifyIdentical => (false, ConflictPolicy::VerifyIdentical),
        ExistingPolicy::Overwrite => (true, ConflictPolicy::Skip),
    };
    let payload = json!({
        "version": 2,
        "source": request.source,
        "concept_type": request.concept_type,
        "id_column": request.id_column,
        "overwrite": overwrite,
        "on_conflict": on_conflict,
        "columns": columns,
        "rows": source.rows,
        "destinations": destinations,
    });
    format!("{:x}", Sha256::digest(payload.to_string().as_bytes()))
}

enum WriteDisposition {
    CreateNew,
    Overwrite { backup: Vec<u8> },
}

struct PlannedWrite {
    relative: String,
    destination: PathBuf,
    candidate: String,
    disposition: WriteDisposition,
}

fn write_new_exclusive(destination: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(destination);
        return Err(error);
    }
    Ok(())
}

struct StagedTemp(PathBuf);

impl StagedTemp {
    fn stage(destination: &Path, bytes: &[u8]) -> io::Result<Self> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let mut name = OsString::from(".");
        name.push(destination.file_name().unwrap_or_default());
        name.push(format!(
            ".okf-write.{}.{}.tmp",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let staged = destination.with_file_name(name);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged)?;
        if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
            drop(file);
            let _ = fs::remove_file(&staged);
            return Err(error);
        }
        Ok(Self(staged))
    }

    fn commit(
        mut self,
        destination: &Path,
        rename: &impl Fn(&Path, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        rename(&self.0, destination)?;
        self.0 = PathBuf::new();
        Ok(())
    }
}

impl Drop for StagedTemp {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty() {
            let _ = fs::remove_file(&self.0);
        }
    }
}

struct RollbackGuard {
    committed: Vec<(PathBuf, WriteDisposition)>,
    created_dirs: Vec<PathBuf>,
}

impl RollbackGuard {
    fn new() -> Self {
        Self {
            committed: Vec::new(),
            created_dirs: Vec::new(),
        }
    }

    fn ensure_parent(&mut self, root: &Path, parent: &Path) -> io::Result<()> {
        let mut missing = Vec::new();
        let mut cur = Some(parent);
        while let Some(dir) = cur {
            if dir.exists() {
                break;
            }
            missing.push(dir.to_path_buf());
            if dir == root {
                break;
            }
            cur = dir.parent();
        }
        for dir in missing.into_iter().rev() {
            match fs::create_dir(&dir) {
                Ok(()) => self.created_dirs.push(dir),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn record_committed(&mut self, destination: PathBuf, disposition: WriteDisposition) {
        self.committed.push((destination, disposition));
    }

    fn disarm(mut self) {
        self.committed.clear();
        self.created_dirs.clear();
    }
}

impl Drop for RollbackGuard {
    fn drop(&mut self) {
        for (destination, disposition) in self.committed.drain(..).rev() {
            match disposition {
                WriteDisposition::CreateNew => {
                    let _ = fs::remove_file(&destination);
                }
                WriteDisposition::Overwrite { backup } => {
                    if let Ok(staged) = StagedTemp::stage(&destination, &backup) {
                        let _ = staged.commit(&destination, &|from, to| fs::rename(from, to));
                    }
                }
            }
        }
        for dir in self.created_dirs.drain(..).rev() {
            let _ = fs::remove_dir(&dir);
        }
    }
}

enum PreparedWrite {
    CreateNew {
        destination: PathBuf,
        bytes: Vec<u8>,
    },
    Overwrite {
        destination: PathBuf,
        staged: StagedTemp,
        backup: Vec<u8>,
    },
}

/// Stage overwrite temporaries before modifying any destination, create new
/// destinations exclusively, and roll back already-written destinations and
/// directories on mid-loop failure.
fn commit_writes(
    root: &Path,
    writes: Vec<PlannedWrite>,
    write_new: impl Fn(&Path, &[u8]) -> io::Result<()>,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<(), ImportError> {
    if writes.is_empty() {
        return Ok(());
    }
    let mut rollback = RollbackGuard::new();
    let mut prepared = Vec::with_capacity(writes.len());
    for entry in writes {
        let failed = |error| ImportError::Write {
            path: entry.destination.clone(),
            error,
        };
        if let Some(parent) = entry.destination.parent() {
            rollback.ensure_parent(root, parent).map_err(&failed)?;
        }
        match entry.disposition {
            WriteDisposition::CreateNew => prepared.push(PreparedWrite::CreateNew {
                destination: entry.destination,
                bytes: entry.candidate.into_bytes(),
            }),
            WriteDisposition::Overwrite { backup } => {
                let staged = StagedTemp::stage(&entry.destination, entry.candidate.as_bytes())
                    .map_err(&failed)?;
                prepared.push(PreparedWrite::Overwrite {
                    destination: entry.destination,
                    staged,
                    backup,
                });
            }
        }
    }
    for entry in prepared {
        match entry {
            PreparedWrite::CreateNew { destination, bytes } => {
                if let Err(error) = write_new(&destination, &bytes) {
                    return Err(ImportError::Write {
                        path: destination,
                        error,
                    });
                }
                rollback.record_committed(destination, WriteDisposition::CreateNew);
            }
            PreparedWrite::Overwrite {
                destination,
                staged,
                backup,
            } => {
                if let Err(error) = staged.commit(&destination, &rename) {
                    return Err(ImportError::Write {
                        path: destination,
                        error,
                    });
                }
                rollback.record_committed(destination, WriteDisposition::Overwrite { backup });
            }
        }
    }
    rollback.disarm();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        dir: PathBuf,
    }

    impl Fixture {
        fn new(name: &str, csv: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("okf-import-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("bundle")).unwrap();
            fs::write(dir.join("source.csv"), csv).unwrap();
            Self { dir }
        }

        fn source(&self) -> String {
            self.dir.join("source.csv").display().to_string()
        }

        fn root(&self) -> PathBuf {
            self.dir.join("bundle")
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn request<'a>(source: &'a str, root: &'a Path) -> ImportRequest<'a> {
        ImportRequest {
            source,
            root,
            concept_type: "Customer Account",
            id_column: Some("id"),
            write: false,
            overwrite: false,
            on_conflict: ConflictPolicy::Skip,
            expected_preview_token: None,
        }
    }

    #[test]
    fn a_preview_names_the_documents_and_a_write_creates_them() {
        let fixture = Fixture::new("write", "id,name,score\nA-1,Ana,1.5\nb 2,Bia,\n");
        let (source, root) = (fixture.source(), fixture.root());
        let preview = import_source(&request(&source, &root)).unwrap();
        assert_eq!(
            preview.would_create,
            ["customer-account/a-1.md", "customer-account/b-2.md"]
        );
        let written = import_source(&ImportRequest {
            write: true,
            expected_preview_token: Some(&preview.preview_token),
            ..request(&source, &root)
        })
        .unwrap();
        assert_eq!(written.created, preview.would_create);
        let text = fs::read_to_string(root.join("customer-account/b-2.md")).unwrap();
        assert_eq!(
            text,
            "---\ntype: Customer Account\nid: b 2\nname: Bia\n---\n"
        );
    }

    #[test]
    fn a_stale_preview_and_duplicate_ids_block_the_write() {
        let fixture = Fixture::new("stale", "id\nx\n");
        let (source, root) = (fixture.source(), fixture.root());
        let preview = import_source(&request(&source, &root)).unwrap();
        fs::create_dir_all(root.join("customer-account")).unwrap();
        fs::write(
            root.join("customer-account/x.md"),
            "---\ntype: Other\n---\n",
        )
        .unwrap();
        let stale = import_source(&ImportRequest {
            write: true,
            expected_preview_token: Some(&preview.preview_token),
            ..request(&source, &root)
        });
        assert!(matches!(stale, Err(ImportError::StalePreview)));

        let fixture = Fixture::new("duplicates", "id\nA\na\n");
        let (source, root) = (fixture.source(), fixture.root());
        let report = import_source(&ImportRequest {
            write: true,
            ..request(&source, &root)
        })
        .unwrap();
        assert_eq!(report.duplicate_ids, ["a"]);
        assert!(report.blocked() && !report.written);
    }

    #[test]
    fn verify_identical_matches_by_parsed_document() {
        let fixture = Fixture::new("verify", "id,name\nx,Ana\ny,Bia\n");
        let (source, root) = (fixture.source(), fixture.root());
        fs::create_dir_all(root.join("customer-account")).unwrap();
        fs::write(
            root.join("customer-account/x.md"),
            "---\nname: 'Ana'\nid: x\ntype: Customer Account\n---\n",
        )
        .unwrap();
        fs::write(
            root.join("customer-account/y.md"),
            "---\ntype: Customer Account\n---\n",
        )
        .unwrap();
        let report = import_source(&ImportRequest {
            on_conflict: ConflictPolicy::VerifyIdentical,
            write: true,
            ..request(&source, &root)
        })
        .unwrap();
        assert_eq!(report.matched_existing, ["customer-account/x.md"]);
        assert_eq!(report.conflicting_existing, ["customer-account/y.md"]);
        assert!(report.blocked() && !report.written);
    }

    #[test]
    fn structured_source_values_keep_shape_and_scalar_leaves_stay_strings() {
        let dir =
            std::env::temp_dir().join(format!("okf-import-structured-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("bundle")).unwrap();
        let source_path = dir.join("source.json");
        fs::write(
            &source_path,
            r#"[{"id":"c-1","folders":["u1","u2"],"meta":{"city":"Porto Velho","number":42},"count":915,"active":true}]"#,
        )
        .unwrap();
        let source = source_path.display().to_string();
        let root = dir.join("bundle");

        let preview = import_source(&request(&source, &root)).unwrap();
        let report = import_source(&ImportRequest {
            write: true,
            expected_preview_token: Some(&preview.preview_token),
            ..request(&source, &root)
        })
        .unwrap();

        assert_eq!(report.created, ["customer-account/c-1.md"]);
        let text = fs::read_to_string(root.join("customer-account/c-1.md")).unwrap();
        let frontmatter = okf_engine::frontmatter_of(&text).unwrap();
        assert_eq!(frontmatter["folders"], json!(["u1", "u2"]));
        assert_eq!(
            frontmatter["meta"],
            json!({"city": "Porto Velho", "number": "42"})
        );
        assert_eq!(frontmatter["count"], "915");
        assert_eq!(frontmatter["active"], "true");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn requests_that_cannot_be_planned_say_why() {
        let fixture = Fixture::new("errors", "type,id\nT,x\n");
        let (source, root) = (fixture.source(), fixture.root());
        let reserved = import_source(&request(&source, &root)).unwrap_err();
        assert!(matches!(reserved, ImportError::ReservedTypeColumn));
        let fixture = Fixture::new("errors2", "name\nx\n");
        let (source, root) = (fixture.source(), fixture.root());
        let unknown = import_source(&request(&source, &root)).unwrap_err();
        assert_eq!(
            unknown.to_string(),
            "id column \"id\" is not a column of the source: name"
        );
        let preview_with_token = import_source(&ImportRequest {
            write: false,
            expected_preview_token: Some("tok"),
            ..request(&source, &root)
        })
        .unwrap_err();
        assert!(matches!(
            preview_with_token,
            ImportError::PreviewTokenWithoutWrite
        ));
    }

    #[test]
    fn non_file_destinations_fail_cleanly_in_planning() {
        // Directory at destination.
        let fixture = Fixture::new("dir-dest", "id,name\nr1,Ana\nr2,Bia\n");
        let (source, root) = (fixture.source(), fixture.root());
        fs::create_dir_all(root.join("customer-account/r2.md")).unwrap();
        let err = import_source(&ImportRequest {
            write: true,
            ..request(&source, &root)
        })
        .unwrap_err();
        assert!(matches!(err, ImportError::InvalidDestination { .. }));
        assert!(!root.join("customer-account/r1.md").exists());

        // Broken symlink at destination.
        #[cfg(unix)]
        {
            let fixture = Fixture::new("symlink-dest", "id,name\nr1,Ana\nr2,Bia\n");
            let (source, root) = (fixture.source(), fixture.root());
            fs::create_dir_all(root.join("customer-account")).unwrap();
            std::os::unix::fs::symlink(
                root.join("nonexistent-target.md"),
                root.join("customer-account/r2.md"),
            )
            .unwrap();
            let err = import_source(&ImportRequest {
                write: true,
                ..request(&source, &root)
            })
            .unwrap_err();
            assert!(matches!(err, ImportError::InvalidDestination { .. }));
            assert!(!root.join("customer-account/r1.md").exists());
        }
    }

    #[test]
    fn commit_writes_rolls_back_created_and_overwritten_files_on_mid_loop_failure() {
        let dir = std::env::temp_dir().join(format!("okf-import-rollback-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("bundle");
        let type_dir = root.join("customer-account");
        fs::create_dir_all(&type_dir).unwrap();
        let first_dest = type_dir.join("r1.md");
        let second_dest = type_dir.join("r2.md");
        let third_dest = type_dir.join("r3.md");
        fs::write(&first_dest, b"original-r1").unwrap();

        let writes = vec![
            PlannedWrite {
                relative: "customer-account/r1.md".into(),
                destination: first_dest.clone(),
                candidate: "new-r1".into(),
                disposition: WriteDisposition::Overwrite {
                    backup: b"original-r1".to_vec(),
                },
            },
            PlannedWrite {
                relative: "customer-account/r2.md".into(),
                destination: second_dest.clone(),
                candidate: "new-r2".into(),
                disposition: WriteDisposition::CreateNew,
            },
            PlannedWrite {
                relative: "customer-account/r3.md".into(),
                destination: third_dest.clone(),
                candidate: "new-r3".into(),
                disposition: WriteDisposition::CreateNew,
            },
        ];

        let err = commit_writes(
            &root,
            writes,
            |destination, bytes| {
                if destination == third_dest {
                    Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "created concurrently",
                    ))
                } else {
                    write_new_exclusive(destination, bytes)
                }
            },
            |from, to| fs::rename(from, to),
        )
        .unwrap_err();
        assert!(matches!(err, ImportError::Write { .. }));
        assert_eq!(fs::read(&first_dest).unwrap(), b"original-r1");
        assert!(!second_dest.exists());
        assert!(!third_dest.exists());
        let leftovers: Vec<_> = fs::read_dir(&type_dir)
            .unwrap()
            .filter_map(|e| e.unwrap().file_name().into_string().ok())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn commit_writes_rolls_back_created_directories_and_refuses_concurrent_file() {
        let dir =
            std::env::temp_dir().join(format!("okf-import-create-new-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("bundle");
        fs::create_dir_all(&root).unwrap();
        let nested = root.join("customer-account/sub");
        let first_dest = nested.join("r1.md");
        let second_dest = nested.join("r2.md");
        let writes = vec![
            PlannedWrite {
                relative: "customer-account/sub/r1.md".into(),
                destination: first_dest.clone(),
                candidate: "new-r1".into(),
                disposition: WriteDisposition::CreateNew,
            },
            PlannedWrite {
                relative: "customer-account/sub/r2.md".into(),
                destination: second_dest.clone(),
                candidate: "new-r2".into(),
                disposition: WriteDisposition::CreateNew,
            },
        ];
        let err = commit_writes(
            &root,
            writes,
            |destination, bytes| {
                if destination == second_dest {
                    fs::write(destination, b"concurrent-winner")?;
                }
                write_new_exclusive(destination, bytes)
            },
            |from, to| fs::rename(from, to),
        )
        .unwrap_err();
        assert!(matches!(err, ImportError::Write { .. }));
        assert!(!first_dest.exists());
        assert_eq!(fs::read(&second_dest).unwrap(), b"concurrent-winner");
        let _ = fs::remove_dir_all(&dir);
    }
}
