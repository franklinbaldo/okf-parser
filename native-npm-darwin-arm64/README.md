---
type: Documentation
title: okf-parser native macOS arm64 package
description: Platform companion that ships the release-matched okf-core executable for npm consumers
---

# @franklinbaldo/okf-parser-native-darwin-arm64

Platform companion for `@franklinbaldo/okf-parser` on macOS arm64.

This package contains the release-matched `okf-core` executable and its paired `libduckdb.dylib`. It is installed as an optional dependency of `@franklinbaldo/okf-parser`; applications should not depend on it directly or hard-code its path.

The companion version always matches the `@franklinbaldo/okf-parser` release that consumes it, so the resolver never needs to negotiate protocol compatibility at runtime.

The executable is built during the release workflow. Rust is never compiled during application installation or startup.
