use std::{
    error::Error,
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

use duckdb::{
    Connection, Result,
    core::{DataChunkHandle, Inserter, LogicalTypeHandle, LogicalTypeId},
    duckdb_entrypoint_c_api,
    vtab::{BindInfo, InitInfo, TableFunctionInfo, VTab},
};
use okf_engine::{BundleData, ConceptRecord, Diagnostic, LinkRecord, ReservedRecord};

#[derive(Debug, Clone, PartialEq, Eq)]
enum ScanStep {
    Batch(std::ops::Range<usize>),
    Exhausted,
}

struct ScanInit {
    cursor: AtomicUsize,
}

impl ScanInit {
    fn new() -> Self {
        Self {
            cursor: AtomicUsize::new(0),
        }
    }

    fn is_exhausted(&self, total: usize) -> bool {
        self.cursor.load(Ordering::Acquire) >= total
    }

    fn next_batch(&self, total: usize, capacity: usize) -> ScanStep {
        if capacity == 0 {
            return ScanStep::Exhausted;
        }
        let mut current = self.cursor.load(Ordering::Acquire);
        loop {
            if current >= total {
                if current != usize::MAX {
                    let _ = self.cursor.compare_exchange(
                        current,
                        usize::MAX,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                }
                return ScanStep::Exhausted;
            }
            let end = current.saturating_add(capacity).min(total);
            match self.cursor.compare_exchange_weak(
                current,
                end,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return ScanStep::Batch(current..end),
                Err(actual) => current = actual,
            }
        }
    }
}

fn init_scan(_: &InitInfo) -> Result<ScanInit, Box<dyn Error>> {
    Ok(ScanInit::new())
}

fn root(bind: &BindInfo) -> String {
    bind.get_parameter(0).to_string()
}

fn load(root: &str, function: &str) -> Result<BundleData, Box<dyn Error>> {
    okf_engine::load_bundle(Path::new(root), &[], 1)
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
    let capacity = safe_capacity(output, columns)?;
    if capacity == 0 {
        output.set_len(0);
        if scan.is_exhausted(rows.len()) {
            return Ok(());
        }
        return Err(std::io::Error::other("duckdb output vector capacity is zero").into());
    }

    match scan.next_batch(rows.len(), capacity) {
        ScanStep::Batch(range) => {
            let count = range.len();
            if let Err(err) = write_rows(output, &rows[range]) {
                output.set_len(0);
                return Err(err);
            }
            output.set_len(count);
        }
        ScanStep::Exhausted => {
            output.set_len(0);
        }
    }
    Ok(())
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

struct Concepts;
struct ConceptsBind {
    rows: Vec<ConceptRecord>,
}

impl VTab for Concepts {
    type BindData = ConceptsBind;
    type InitData = ScanInit;

    fn bind(bind: &BindInfo) -> Result<Self::BindData, Box<dyn Error>> {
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
            rows: load(&root(bind), "okf_concepts")?.concepts,
        })
    }

    fn init(info: &InitInfo) -> Result<Self::InitData, Box<dyn Error>> {
        init_scan(info)
    }

    fn func(
        func: &TableFunctionInfo<Self>,
        output: &mut DataChunkHandle,
    ) -> Result<(), Box<dyn Error>> {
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
        varchar(bind, "source_id");
        varchar(bind, "raw_target");
        varchar(bind, "target_id");
        bind.add_result_column("exists", LogicalTypeId::Boolean.into());
        varchar(bind, "origin");
        Ok(LinksBind {
            rows: load(&root(bind), "okf_links")?.links,
        })
    }

    fn init(info: &InitInfo) -> Result<Self::InitData, Box<dyn Error>> {
        init_scan(info)
    }

    fn func(
        func: &TableFunctionInfo<Self>,
        output: &mut DataChunkHandle,
    ) -> Result<(), Box<dyn Error>> {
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
            let mut vector = output.flat_vector(3);
            let count = batch.len();
            if count > vector.capacity() {
                return Err(std::io::Error::other(format!(
                    "okf_links column 3 vector capacity {} is smaller than batch length {count}",
                    vector.capacity()
                ))
                .into());
            }
            // SAFETY: Column 3 is declared as `LogicalTypeId::Boolean`, `count <= vector.capacity()`,
            // and `vector` has exclusive mutable access to the column buffer for this call.
            let values = unsafe { vector.as_mut_slice_with_len::<bool>(count) };
            for (out_row, row) in batch.iter().enumerate() {
                values[out_row] = row.exists;
            }
            Ok(())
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
        for name in ["path", "filename", "body"] {
            varchar(bind, name);
        }
        Ok(ReservedBind {
            rows: load(&root(bind), "okf_reserved")?.reserved,
        })
    }

    fn init(info: &InitInfo) -> Result<Self::InitData, Box<dyn Error>> {
        init_scan(info)
    }

    fn func(
        func: &TableFunctionInfo<Self>,
        output: &mut DataChunkHandle,
    ) -> Result<(), Box<dyn Error>> {
        let rows = &func.get_bind_data().rows;
        emit_chunk(rows, func.get_init_data(), output, 3, |output, batch| {
            for (out_row, row) in batch.iter().enumerate() {
                output.flat_vector(0).insert(out_row, row.path.as_str());
                output.flat_vector(1).insert(out_row, row.filename.as_str());
                output.flat_vector(2).insert(out_row, row.body.as_str());
            }
            Ok(())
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
        for name in ["code", "severity", "path", "message"] {
            varchar(bind, name);
        }
        Ok(DiagnosticsBind {
            rows: load(&root(bind), "okf_diagnostics")?.diagnostics,
        })
    }

    fn init(info: &InitInfo) -> Result<Self::InitData, Box<dyn Error>> {
        init_scan(info)
    }

    fn func(
        func: &TableFunctionInfo<Self>,
        output: &mut DataChunkHandle,
    ) -> Result<(), Box<dyn Error>> {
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
        assert_eq!(scan.next_batch(5, 2), ScanStep::Batch(0..2));
        assert_eq!(scan.next_batch(5, 2), ScanStep::Batch(2..4));
        assert_eq!(scan.next_batch(5, 2), ScanStep::Batch(4..5));
        assert_eq!(scan.next_batch(5, 2), ScanStep::Exhausted);
    }

    #[test]
    fn exact_boundary() {
        let scan = ScanInit::new();
        assert_eq!(scan.next_batch(4, 2), ScanStep::Batch(0..2));
        assert_eq!(scan.next_batch(4, 2), ScanStep::Batch(2..4));
        assert_eq!(scan.next_batch(4, 2), ScanStep::Exhausted);

        let exact_single = ScanInit::new();
        assert_eq!(exact_single.next_batch(3, 3), ScanStep::Batch(0..3));
        assert_eq!(exact_single.next_batch(3, 3), ScanStep::Exhausted);

        let empty = ScanInit::new();
        assert_eq!(empty.next_batch(0, 2), ScanStep::Exhausted);
        assert_eq!(empty.next_batch(0, 2), ScanStep::Exhausted);
    }

    #[test]
    fn repeated_calls_after_exhaustion() {
        let scan = ScanInit::new();
        assert_eq!(scan.next_batch(3, 2), ScanStep::Batch(0..2));
        assert_eq!(scan.next_batch(3, 2), ScanStep::Batch(2..3));

        for capacity in [1, 2, 2048, usize::MAX] {
            for _ in 0..10 {
                assert_eq!(scan.next_batch(3, capacity), ScanStep::Exhausted);
            }
        }
        // Exhausted remains absorbing even if called with a larger total later.
        assert_eq!(scan.next_batch(10, 2), ScanStep::Exhausted);
        assert_eq!(scan.cursor.load(Ordering::Acquire), usize::MAX);
    }

    #[test]
    fn capacity_zero() {
        let scan = ScanInit::new();
        assert_eq!(scan.next_batch(5, 0), ScanStep::Exhausted);
        assert!(!scan.is_exhausted(5));
        assert_eq!(scan.cursor.load(Ordering::Acquire), 0);

        // Cursor was not corrupted or lost, so a subsequent non-zero capacity still reads all rows.
        assert_eq!(scan.next_batch(5, 3), ScanStep::Batch(0..3));
        assert_eq!(scan.next_batch(5, 0), ScanStep::Exhausted);
        assert!(!scan.is_exhausted(5));
        assert_eq!(scan.next_batch(5, 3), ScanStep::Batch(3..5));
        assert!(scan.is_exhausted(5));
        assert_eq!(scan.next_batch(5, 0), ScanStep::Exhausted);
        assert_eq!(scan.next_batch(5, 3), ScanStep::Exhausted);
    }

    #[test]
    fn usize_max_saturation_and_non_wraparound() {
        let large_cap = ScanInit::new();
        assert_eq!(large_cap.next_batch(5, usize::MAX), ScanStep::Batch(0..5));
        assert_eq!(large_cap.next_batch(5, usize::MAX), ScanStep::Exhausted);
        assert_eq!(large_cap.next_batch(5, 1), ScanStep::Exhausted);

        let near_max = ScanInit {
            cursor: AtomicUsize::new(usize::MAX - 3),
        };
        assert_eq!(
            near_max.next_batch(usize::MAX, 10),
            ScanStep::Batch((usize::MAX - 3)..usize::MAX)
        );
        assert_eq!(near_max.next_batch(usize::MAX, 10), ScanStep::Exhausted);
        assert_eq!(
            near_max.next_batch(usize::MAX, usize::MAX),
            ScanStep::Exhausted
        );
        assert_eq!(near_max.cursor.load(Ordering::Acquire), usize::MAX);

        let at_max = ScanInit {
            cursor: AtomicUsize::new(usize::MAX),
        };
        assert_eq!(at_max.next_batch(10, 5), ScanStep::Exhausted);
        assert_eq!(at_max.next_batch(usize::MAX, 5), ScanStep::Exhausted);
        assert_eq!(at_max.cursor.load(Ordering::Acquire), usize::MAX);
    }

    #[test]
    fn concurrent_pagination_covers_every_row_once() {
        use std::sync::{Arc, Mutex};

        let total = 1000usize;
        let scan = Arc::new(ScanInit::new());
        let seen = Arc::new(Mutex::new(vec![0usize; total]));

        std::thread::scope(|scope| {
            for _ in 0..4 {
                let scan = Arc::clone(&scan);
                let seen = Arc::clone(&seen);
                scope.spawn(move || {
                    while let ScanStep::Batch(range) = scan.next_batch(total, 7) {
                        let mut counts = seen.lock().unwrap();
                        for idx in range {
                            counts[idx] += 1;
                        }
                    }
                    assert_eq!(scan.next_batch(total, 7), ScanStep::Exhausted);
                });
            }
        });

        let counts = seen.lock().unwrap();
        assert!(counts.iter().all(|&c| c == 1));
    }
}
