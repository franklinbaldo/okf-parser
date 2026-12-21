---
type: Release Note
title: Make rust-core CLI, MCP, protocol, and Python bridge state machines explicit
---

Eliminates remaining implicit state machines across `rust-core` (CLI, MCP server, JSON protocol, and Python renderer bridge):

- **`python.rs`**: Ignores empty `OKF_PYTHON`, looks up sibling `python3` on Unix, forces UTF-8 subprocess I/O (`PYTHONUTF8=1`, `PYTHONIOENCODING=utf-8`), and streams stdin on a scoped thread while draining stdout/stderr via `wait_with_output()` (tolerating `BrokenPipe` so early-exiting stderr is preserved and avoiding deadlocks/zombies).
- **`commands.rs`**: Adds `NonEmpty<T>`, `CheckOptions` with validated `SpecPolicy`, invariant-preserving `InitOutcome` (`BlockedInit`, `Previewed`, `Written`) and `FormatOutcome` (`UncleanCheck`, `WrittenClean`, `WrittenChanged`, `WriteSkipped`), `ExportFailure` separating export collisions from failures, and unified `RelationalSpec`/`RenderTarget`/`SchemaTarget`/`RenderedSchema` checking GraphQL exclusions before `--refs=embed` without `unreachable!`.
- **`mcp.rs` & `main.rs`**: Adds `ArgPresence<T>` so explicit `on_conflict: "skip"` with `overwrite: true`, explicit `zod_import` on non-Zod formats, and explicit `refs` on GraphQL are rejected while preserving MCP JSON schemas; rejects `limit: 0` via `NonZeroUsize` in MCP `search`/`sql`; introduces validated `BindHost` and non-empty `allowed_hosts`; replaces unused `tokio/process` with `tokio/signal` and wires graceful HTTP shutdown with cancellation token propagation.
- **`protocol.rs`**: Preserves `WriteError::Load` classification in `ProtocolError::from_write`, maps `QueryError::Typed(TypedTableError::Db(_))` and `ExportFailure::Typed(TypedTableError::Db(_))` to `ErrorKind::Io`, removes wildcard matching on `ExportFailure`, uses `BundlePath` in `discover`, and keeps backward wire compatibility for `schema`.
