---
type: Release Note
title: Rust protocol coverage for TypeScript shell and Python JCS cleanup
---

Closes the remaining `rust-core` protocol gaps needed to make `@franklinbaldo/okf-parser` a zero-dependency Rust shell, hardens commit message formatting, and removes the last pure-Python JCS duplicate (`okf_parser.digests`).

- **`okf-engine`**: `ParsedText` now emits `frontmatter_json` (computed with `sorted_json`, pinned against `conformance/content-digests.json`), and `git_commit::try_format` enforces empty/multiline subject, reserved keys, invalid `type`, duplicate `--- okf` envelopes in the body, and plain bodies opening with `--- okf`.
- **`rust-core`**: Added hidden protocol commands `__inventory`, `__graph`, and `__format-text`; switched `__git-commit` formatting to `try_format` so validation errors return `invalid`; removed the orphaned `__read-source` command; updated stale CLI pass-through comments.
- **Python (`okf_parser`)**: Deleted `src/okf_parser/digests.py` and switched `ParsedDocument.frontmatter_json` to the Rust-provided value from `__parse`; removed the obsolete `typed_tables.py` ruff ignore and stale `type_specs.py` docstring.
