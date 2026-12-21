---
type: Release Note
title: Multi-platform npm native companions across all five wheel targets
---

Expands npm native binary companion packaging from `linux-x64` to all five platforms built by the release wheel matrix (`linux-x64`, `linux-arm64`, `darwin-x64`, `darwin-arm64`, `win32-x64`) and wires the compiled Rust binary into the TypeScript CI job.

- **New companion packages**: Added `native-npm-linux-arm64`, `native-npm-darwin-x64`, `native-npm-darwin-arm64`, and `native-npm-win32-x64`, all listed in `@franklinbaldo/okf-parser`'s `optionalDependencies`.
- **Resolver (`typescript/src/rust-core.ts`)**: Added exported `nativePackageNameFor(platform, arch)` covering all five supported `(platform, arch)` pairs.
- **Release & version tooling**: Generalized `scripts/native_from_wheel.py`, `scripts/sync_versions.py`, `scripts/release_contract.py`, and `scripts/registry_state.py` to extract, verify, version-sync, and publish all five platform companions before `@franklinbaldo/okf-parser` and `@franklinbaldo/okf-parser-duckdb` (preserving legacy `npm-native` manifest compatibility in `registry_state.py`).
- **Workflows**: Updated `publish.yml` and `release-dry-run.yml` to build and verify all five native npm tarballs; wired the compiled `ci-okf-core-linux-x64` binary from `rust-core` into `ci.yml`'s `typescript-quality` clean-consumer smoke test.
