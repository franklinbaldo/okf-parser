---
type: Documentation
title: Native engine selection
description: How okf-parser installs and discovers its Rust engine in Python and TypeScript
---

# Native engine selection

Applications should call the ordinary public loaders:

```python
from okf_parser import load_bundle

bundle = load_bundle(root)
```

```ts
import { loadBundle } from "@franklinbaldo/okf-parser";

const bundle = await loadBundle(root);
```

No application code needs to locate a Rust executable.

Resolution is deterministic:

1. an explicit `rust_core` / `rustCore` expert override;
2. a release-matched native engine installed by the Python or npm distribution (`okf-parser` for Python, `okf-core` inside the platform npm companion package);
3. the `OKF_CORE` environment override;
4. the distribution-specific executable on `PATH`.

**Neither Python nor TypeScript has a fallback.** The Rust binary is the only
implementation ([RFC 0024](../rfcs/0024-rust-native-core.md)). If none is found,
Python raises `NativeBinaryMissingError` and TypeScript throws `RustCoreError`.
Every protocol response carries `protocol: 1`, and a binary speaking a different
version is rejected rather than misread.

If a selected Rust engine starts and fails, the request fails cleanly.

## Python packaging

`okf-parser` is the only Python distribution and `okf-parser` is its only installed entry point. The platform wheel uses that executable for the whole CLI: it answers `check`, `inventory`, `graph`, `init`, `search`, `sql`, `apply`, `import`, `format`, `schema`, `duckdb`, `packs`, `add-pack`, the `serve` MCP command, and the private protocol commands natively. There is no separate `okf-parser-native` PyPI project or runtime dependency. Maturin installs the executable into the active interpreter's scripts directory, which the loader checks directly, so virtual environments work without deployment-specific paths.

A source installation builds that same executable as part of building the `okf-parser` wheel, compiling DuckDB in (the default `bundled` feature). Platform wheels instead ship DuckDB's own prebuilt library next to the executable (see [releasing](releasing.md)). For a quick local build, do what CI does:

```bash
eval "$(uv run --script scripts/fetch_libduckdb.py --runtime | sed 's/^/export /')"
MATURIN_PEP517_ARGS=--no-default-features --features full uv sync
```

Release automation tests both the platform wheel and source distribution as fresh consumers before publication.

## npm packaging

`@franklinbaldo/okf-parser` is a zero-dependency ESM shell that declares five platform companion packages as `optionalDependencies`:

- `@franklinbaldo/okf-parser-native-linux-x64`
- `@franklinbaldo/okf-parser-native-linux-arm64`
- `@franklinbaldo/okf-parser-native-darwin-x64`
- `@franklinbaldo/okf-parser-native-darwin-arm64`
- `@franklinbaldo/okf-parser-native-win32-x64`

Each companion contains the release-matched `okf-core` executable (`okf-core.exe` on Windows) and its paired DuckDB shared library (`libduckdb.so`, `libduckdb.dylib`, or `duckdb.dll`) under `bin/`. The TypeScript resolver discovers that package directly from `node_modules` before consulting `OKF_CORE` or `PATH`.

Installing with `--omit=optional` without setting `OKF_CORE` or providing `okf-core` on `PATH` causes API and CLI calls to fail fast with `RustCoreError`.

The npm native companions never compile Rust during package installation or application startup. Release automation reuses the exact bytes from each platform wheel and verifies the packaged tarballs in fresh consumer environments.
