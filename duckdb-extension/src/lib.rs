use std::{
    error::Error,
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::Mutex,
};

use duckdb::{
    Connection, Result,
    core::{DataChunkHandle, Inserter, LogicalTypeHandle, LogicalTypeId},
    duckdb_entrypoint_c_api,
    vtab::{BindInfo, InitInfo, TableFunctionInfo, VTab},
};
use okf_engine::{BundleData, ConceptRecord, Diagnostic, LinkRecord, ReservedRecord};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanState {
    Reading { next: usize },
    Exhausted,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ScanOutcome {
    Batch(std::ops::Range<usize>),
    Exhausted,
    ZeroCapacity,
    Failed,
}

struct ScanInit {
    state: Mutex<ScanState>,
}

impl ScanInit {
    fn new() -> Self {
        Self {
            state: Mutex::new(ScanState::Reading { next: 0 }),
        }
    }

    fn mark_failed(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *state = ScanState::Failed;
    }

    fn next_batch(&self, total: usize, capacity: usize) -> ScanOutcome {
        let Ok(mut state) = self.state.lock() else {
            return ScanOutcome::Failed;
        };
        match *state {
            ScanState::Failed => ScanOutcome::Failed,
            ScanState::Exhausted => ScanOutcome::Exhausted,
            ScanState::Reading { next } => {
                if next >= total {
                    *state = ScanState::Exhausted;
                    return ScanOutcome::Exhausted;
                }
                if capacity == 0 {
                    return ScanOutcome::ZeroCapacity;
                }
                let end = next.saturating_add(capacity).min(total);
                *state = if end >= total {
                    ScanState::Exhausted
                } else {
                    ScanState::Reading { next: end }
                };
                ScanOutcome::Batch(next..end)
            }
        }
    }
}

fn sanitize_error(err: Box<dyn Error>) -> Box<dyn Error> {
    let message = err.to_string();
    if message.contains('\0') {
        std::io::Error::other(message.replace('\0', "\\0")).into()
    } else {
        err
    }
}

fn panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_owned()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "unexpected panic in okf duckdb extension".to_owned()
    }
}

fn ffi_guard<T, F>(f: F) -> Result<T, Box<dyn Error>>
where
    F: FnOnce() -> Result<T, Box<dyn Error>>,
{
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(result) => result.map_err(sanitize_error),
        Err(payload) => Err(sanitize_error(
            std::io::Error::other(format!(
                "panic in okf extension: {}",
                panic_message(payload)
            ))
            .into(),
        )),
    }
}

fn init_scan(_: &InitInfo) -> Result<ScanInit, Box<dyn Error>> {
    Ok(ScanInit::new())
}

enum RootParam {
    Missing,
    Null,
    Path(String),
}

fn read_root_param(bind: &BindInfo) -> RootParam {
    if bind.get_parameter_count() < 1 {
        return RootParam::Missing;
    }
    let param = bind.get_parameter(0);
    if param.is_null() {
        RootParam::Null
    } else {
        RootParam::Path(param.to_string())
    }
}

fn load_for_bind(bind: &BindInfo, function: &str) -> Result<BundleData, Box<dyn Error>> {
    let root = match read_root_param(bind) {
        RootParam::Missing => {
            return Err(
                std::io::Error::other(format!("{function}: missing bundle root argument")).into(),
            );
        }
        RootParam::Null => {
            return Err(
                std::io::Error::other(format!("{function}: bundle root argument is NULL")).into(),
            );
        }
        RootParam::Path(root) => root,
    };
    okf_engine::load_bundle(Path::new(&root), &[], 1)
        .map_err(|message| std::io::Error::other(format!("{function}: {message}")).into())
}

fn safe_capacity(output: &DataChunkHandle, columns: usize) -> Result<usize, Box<dyn Error>> {
    let available = output.num_columns();
    if available < columns {
        return Err(std::io::Error::other(format!(
            "expected at least {columns} output columns, got {available}"
        ))
        .into());
    }
    Ok((0..columns)
        .map(|col| output.flat_vector(col).capacity())
        .min()
        .unwrap_or(0))
}

fn emit_chunk<T, F>(
    rows: &[T],
    scan: &ScanInit,
    output: &mut DataChunkHandle,
    columns: usize,
    write_rows: F,
) -> Result<(), Box<dyn Error>>
where
    F: FnOnce(&mut DataChunkHandle, &[T]) -> Result<(), Box<dyn Error>>,
{
    let capacity = match safe_capacity(output, columns) {
        Ok(capacity) => capacity,
        Err(err) => {
            output.set_len(0);
            scan.mark_failed();
            return Err(err);
        }
    };

    match scan.next_batch(rows.len(), capacity) {
        ScanOutcome::Batch(range) => {
            let count = range.len();
            if let Err(err) = write_rows(output, &rows[range]) {
                output.set_len(0);
                scan.mark_failed();
                return Err(err);
            }
            output.set_len(count);
            Ok(())
        }
        ScanOutcome::Exhausted => {
            output.set_len(0);
            Ok(())
        }
        ScanOutcome::ZeroCapacity => {
            output.set_len(0);
            scan.mark_failed();
            Err(std::io::Error::other("duckdb output vector capacity is zero").into())
        }
        ScanOutcome::Failed => {
            output.set_len(0);
            Err(std::io::Error::other("scan aborted after an earlier error").into())
        }
    }
}

fn varchar(bind: &BindInfo, name: &str) {
    bind.add_result_column(name, LogicalTypeId::Varchar.into());
}

fn insert_optional(output: &mut DataChunkHandle, column: usize, row: usize, value: Option<&str>) {
    let mut vector = output.flat_vector(column);
    match value {
        Some(value) => vector.insert(row, value),
        None => vector.set_null(row),
    }
}

fn write_bool_column(
    output: &mut DataChunkHandle,
    column: usize,
    values: impl ExactSizeIterator<Item = bool>,
) -> Result<(), Box<dyn Error>> {
    let vector = output.flat_vector(column);
    let count = values.len();
    if count > vector.capacity() {
        return Err(std::io::Error::other(format!(
            "okf_links column {column} vector capacity {} is smaller than batch length {count}",
            vector.capacity()
        ))
        .into());
    }
    // SAFETY: Column is declared as `LogicalTypeId::Boolean` (1 byte per row),
    // `count <= vector.capacity()`, and writing `u8` (`0` or `1`) via raw pointer
    // avoids creating `&mut [bool]` over uninitialized vector memory.
    let ptr: *mut u8 = unsafe { vector.as_mut_ptr::<u8>() };
    if count > 0 && ptr.is_null() {
        return Err(std::io::Error::other(format!(
            "okf_links column {column} data pointer is null"
        ))
        .into());
    }
    for (out_row, value) in values.enumerate() {
        // SAFETY: `out_row < count <= vector.capacity()` and `ptr` is non-null.
        unsafe {
            ptr.add(out_row).write(u8::from(value));
        }
    }
    Ok(())
}

struct Concepts;
struct ConceptsBind {
    rows: Vec<ConceptRecord>,
}

impl VTab for Concepts {
    type BindData = ConceptsBind;
    type InitData = ScanInit;

    fn bind(bind: &BindInfo) -> Result<Self::BindData, Box<dyn Error>> {
        ffi_guard(|| {
            for name in [
                "concept_id",
                "logical_key",
                "path",
                "concept_type",
                "title",
                "description",
                "source_digest",
                "parsed_digest",
                "frontmatter_json",
                "body",
            ] {
                varchar(bind, name);
            }
            Ok(ConceptsBind {
                rows: load_for_bind(bind, "okf_concepts")?.concepts,
            })
        })
    }

    fn init(info: &InitInfo) -> Result<Self::InitData, Box<dyn Error>> {
        ffi_guard(|| init_scan(info))
    }

    fn func(
        func: &TableFunctionInfo<Self>,
        output: &mut DataChunkHandle,
    ) -> Result<(), Box<dyn Error>> {
        ffi_guard(|| {
            let rows = &func.get_bind_data().rows;
            emit_chunk(rows, func.get_init_data(), output, 10, |output, batch| {
                for (out_row, row) in batch.iter().enumerate() {
                    output
                        .flat_vector(0)
                        .insert(out_row, row.concept_id.as_str());
                    output
                        .flat_vector(1)
                        .insert(out_row, row.logical_key.as_str());
                    output.flat_vector(2).insert(out_row, row.path.as_str());
                    output
                        .flat_vector(3)
                        .insert(out_row, row.concept_type.as_str());
                    insert_optional(output, 4, out_row, row.title.as_deref());
                    insert_optional(output, 5, out_row, row.description.as_deref());
                    output
                        .flat_vector(6)
                        .insert(out_row, row.source_digest.as_str());
                    output
                        .flat_vector(7)
                        .insert(out_row, row.parsed_digest.as_str());
                    output
                        .flat_vector(8)
                        .insert(out_row, row.frontmatter_json.as_str());
                    output.flat_vector(9).insert(out_row, row.body.as_str());
                }
                Ok(())
            })
        })
    }

    fn parameters() -> Option<Vec<LogicalTypeHandle>> {
        Some(vec![LogicalTypeId::Varchar.into()])
    }
}

struct Links;
struct LinksBind {
    rows: Vec<LinkRecord>,
}

impl VTab for Links {
    type BindData = LinksBind;
    type InitData = ScanInit;

    fn bind(bind: &BindInfo) -> Result<Self::BindData, Box<dyn Error>> {
        ffi_guard(|| {
            varchar(bind, "source_id");
            varchar(bind, "raw_target");
            varchar(bind, "target_id");
            bind.add_result_column("exists", LogicalTypeId::Boolean.into());
            varchar(bind, "origin");
            Ok(LinksBind {
                rows: load_for_bind(bind, "okf_links")?.links,
            })
        })
    }

    fn init(info: &InitInfo) -> Result<Self::InitData, Box<dyn Error>> {
        ffi_guard(|| init_scan(info))
    }

    fn func(
        func: &TableFunctionInfo<Self>,
        output: &mut DataChunkHandle,
    ) -> Result<(), Box<dyn Error>> {
        ffi_guard(|| {
            let rows = &func.get_bind_data().rows;
            emit_chunk(rows, func.get_init_data(), output, 5, |output, batch| {
                for (out_row, row) in batch.iter().enumerate() {
                    output
                        .flat_vector(0)
                        .insert(out_row, row.source_id.as_str());
                    output
                        .flat_vector(1)
                        .insert(out_row, row.raw_target.as_str());
                    insert_optional(output, 2, out_row, row.target_id.as_deref());
                    output.flat_vector(4).insert(out_row, row.origin.as_str());
                }
                write_bool_column(output, 3, batch.iter().map(|row| row.exists))
            })
        })
    }

    fn parameters() -> Option<Vec<LogicalTypeHandle>> {
        Some(vec![LogicalTypeId::Varchar.into()])
    }
}

struct Reserved;
struct ReservedBind {
    rows: Vec<ReservedRecord>,
}

impl VTab for Reserved {
    type BindData = ReservedBind;
    type InitData = ScanInit;

    fn bind(bind: &BindInfo) -> Result<Self::BindData, Box<dyn Error>> {
        ffi_guard(|| {
            for name in ["path", "filename", "body"] {
                varchar(bind, name);
            }
            Ok(ReservedBind {
                rows: load_for_bind(bind, "okf_reserved")?.reserved,
            })
        })
    }

    fn init(info: &InitInfo) -> Result<Self::InitData, Box<dyn Error>> {
        ffi_guard(|| init_scan(info))
    }

    fn func(
        func: &TableFunctionInfo<Self>,
        output: &mut DataChunkHandle,
    ) -> Result<(), Box<dyn Error>> {
        ffi_guard(|| {
            let rows = &func.get_bind_data().rows;
            emit_chunk(rows, func.get_init_data(), output, 3, |output, batch| {
                for (out_row, row) in batch.iter().enumerate() {
                    output.flat_vector(0).insert(out_row, row.path.as_str());
                    output.flat_vector(1).insert(out_row, row.filename.as_str());
                    output.flat_vector(2).insert(out_row, row.body.as_str());
                }
                Ok(())
            })
        })
    }

    fn parameters() -> Option<Vec<LogicalTypeHandle>> {
        Some(vec![LogicalTypeId::Varchar.into()])
    }
}

struct Diagnostics;
struct DiagnosticsBind {
    rows: Vec<Diagnostic>,
}

impl VTab for Diagnostics {
    type BindData = DiagnosticsBind;
    type InitData = ScanInit;

    fn bind(bind: &BindInfo) -> Result<Self::BindData, Box<dyn Error>> {
        ffi_guard(|| {
            for name in ["code", "severity", "path", "message"] {
                varchar(bind, name);
            }
            Ok(DiagnosticsBind {
                rows: load_for_bind(bind, "okf_diagnostics")?.diagnostics,
            })
        })
    }

    fn init(info: &InitInfo) -> Result<Self::InitData, Box<dyn Error>> {
        ffi_guard(|| init_scan(info))
    }

    fn func(
        func: &TableFunctionInfo<Self>,
        output: &mut DataChunkHandle,
    ) -> Result<(), Box<dyn Error>> {
        ffi_guard(|| {
            let rows = &func.get_bind_data().rows;
            emit_chunk(rows, func.get_init_data(), output, 4, |output, batch| {
                for (out_row, row) in batch.iter().enumerate() {
                    output.flat_vector(0).insert(out_row, row.code.as_str());
                    output.flat_vector(1).insert(out_row, row.severity.as_str());
                    output.flat_vector(2).insert(out_row, row.path.as_str());
                    output.flat_vector(3).insert(out_row, row.message.as_str());
                }
                Ok(())
            })
        })
    }

    fn parameters() -> Option<Vec<LogicalTypeHandle>> {
        Some(vec![LogicalTypeId::Varchar.into()])
    }
}

#[duckdb_entrypoint_c_api(ext_name = "okf", min_duckdb_version = "v1.5.4")]
pub fn extension_entrypoint(con: Connection) -> Result<(), Box<dyn Error>> {
    con.register_table_function::<Concepts>("okf_concepts")?;
    con.register_table_function::<Links>("okf_links")?;
    con.register_table_function::<Reserved>("okf_reserved")?;
    con.register_table_function::<Diagnostics>("okf_diagnostics")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_pagination() {
        let scan = ScanInit::new();
        assert_eq!(scan.next_batch(5, 2), ScanOutcome::Batch(0..2));
        assert_eq!(scan.next_batch(5, 2), ScanOutcome::Batch(2..4));
        assert_eq!(scan.next_batch(5, 2), ScanOutcome::Batch(4..5));
        assert_eq!(scan.next_batch(5, 2), ScanOutcome::Exhausted);
    }

    #[test]
    fn exact_boundary() {
        let scan = ScanInit::new();
        assert_eq!(scan.next_batch(4, 2), ScanOutcome::Batch(0..2));
        assert_eq!(scan.next_batch(4, 2), ScanOutcome::Batch(2..4));
        assert_eq!(scan.next_batch(4, 2), ScanOutcome::Exhausted);

        let exact_single = ScanInit::new();
        assert_eq!(exact_single.next_batch(3, 3), ScanOutcome::Batch(0..3));
        assert_eq!(exact_single.next_batch(3, 3), ScanOutcome::Exhausted);

        let empty = ScanInit::new();
        assert_eq!(empty.next_batch(0, 2), ScanOutcome::Exhausted);
        assert_eq!(empty.next_batch(0, 2), ScanOutcome::Exhausted);
    }

    #[test]
    fn repeated_calls_after_exhaustion() {
        let scan = ScanInit::new();
        assert_eq!(scan.next_batch(3, 2), ScanOutcome::Batch(0..2));
        assert_eq!(scan.next_batch(3, 2), ScanOutcome::Batch(2..3));

        for capacity in [0, 1, 2, 2048, usize::MAX] {
            for _ in 0..10 {
                assert_eq!(scan.next_batch(3, capacity), ScanOutcome::Exhausted);
            }
        }
        // Exhausted remains absorbing even if called with a larger total later.
        assert_eq!(scan.next_batch(10, 2), ScanOutcome::Exhausted);
        assert_eq!(*scan.state.lock().unwrap(), ScanState::Exhausted);
    }

    #[test]
    fn capacity_zero_does_not_corrupt_cursor() {
        let scan = ScanInit::new();
        assert_eq!(scan.next_batch(5, 0), ScanOutcome::ZeroCapacity);
        assert_eq!(*scan.state.lock().unwrap(), ScanState::Reading { next: 0 });

        assert_eq!(scan.next_batch(5, 3), ScanOutcome::Batch(0..3));
        assert_eq!(scan.next_batch(5, 0), ScanOutcome::ZeroCapacity);
        assert_eq!(*scan.state.lock().unwrap(), ScanState::Reading { next: 3 });
        assert_eq!(scan.next_batch(5, 3), ScanOutcome::Batch(3..5));
        assert_eq!(scan.next_batch(5, 0), ScanOutcome::Exhausted);
        assert_eq!(scan.next_batch(5, 3), ScanOutcome::Exhausted);
    }

    #[test]
    fn failed_state_is_absorbing() {
        let scan = ScanInit::new();
        assert_eq!(scan.next_batch(5, 2), ScanOutcome::Batch(0..2));
        scan.mark_failed();
        assert_eq!(scan.next_batch(5, 2), ScanOutcome::Failed);
        assert_eq!(scan.next_batch(0, 2), ScanOutcome::Failed);
        assert_eq!(scan.next_batch(5, 0), ScanOutcome::Failed);
    }

    #[test]
    fn usize_max_saturation_and_non_wraparound() {
        let large_cap = ScanInit::new();
        assert_eq!(
            large_cap.next_batch(5, usize::MAX),
            ScanOutcome::Batch(0..5)
        );
        assert_eq!(large_cap.next_batch(5, usize::MAX), ScanOutcome::Exhausted);
        assert_eq!(large_cap.next_batch(5, 1), ScanOutcome::Exhausted);

        let near_max = ScanInit {
            state: Mutex::new(ScanState::Reading {
                next: usize::MAX - 3,
            }),
        };
        assert_eq!(
            near_max.next_batch(usize::MAX, 10),
            ScanOutcome::Batch((usize::MAX - 3)..usize::MAX)
        );
        assert_eq!(near_max.next_batch(usize::MAX, 10), ScanOutcome::Exhausted);
        assert_eq!(
            near_max.next_batch(usize::MAX, usize::MAX),
            ScanOutcome::Exhausted
        );
        assert_eq!(*near_max.state.lock().unwrap(), ScanState::Exhausted);
    }

    #[test]
    fn concurrent_pagination_covers_every_row_once() {
        use std::sync::Arc;

        let total = 1000usize;
        let scan = Arc::new(ScanInit::new());
        let seen = Arc::new(Mutex::new(vec![0usize; total]));

        std::thread::scope(|scope| {
            for _ in 0..4 {
                let scan = Arc::clone(&scan);
                let seen = Arc::clone(&seen);
                scope.spawn(move || {
                    while let ScanOutcome::Batch(range) = scan.next_batch(total, 7) {
                        let mut counts = seen.lock().unwrap();
                        for idx in range {
                            counts[idx] += 1;
                        }
                    }
                    assert_eq!(scan.next_batch(total, 7), ScanOutcome::Exhausted);
                });
            }
        });

        let counts = seen.lock().unwrap();
        assert!(counts.iter().all(|&c| c == 1));
    }

    #[test]
    fn ffi_guard_catches_panics_and_sanitizes_nul_bytes() {
        let panic_err = ffi_guard::<(), _>(|| panic!("boom\0inside")).unwrap_err();
        let message = panic_err.to_string();
        assert!(message.contains("boom\\0inside"), "{message}");
        assert!(!message.contains('\0'), "{message:?}");

        let nul_err =
            ffi_guard::<(), _>(|| Err(std::io::Error::other("bad\0path").into())).unwrap_err();
        assert_eq!(nul_err.to_string(), "bad\\0path");
    }
}
