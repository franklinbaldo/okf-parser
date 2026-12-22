---
type: Release Note
title: Fix publish.yml resume mode and make npm publishing optional
---

Fixes `.github/workflows/publish.yml` so `workflow_dispatch` runs with `resume_run_id` execute downstream jobs, and makes npm publication opt-in so releases can ship PyPI + GitHub Release without npm credentials.

- **Explicit downstream `if:` guards**: Added `!cancelled()` conditions to `publish`, `publish-npm`, `smoke-test-public-index`, and `finalize` so GitHub Actions' implicit `success()` does not propagate the `skipped` state of `fresh`-only build jobs across `build`.
- **Optional npm publishing**: Added a `publish_npm` `workflow_dispatch` input (`auto` | `true` | `false`, defaulting to repository variable `PUBLISH_NPM == 'true'`, off when unset). When disabled, `publish-npm` must be `skipped` and `smoke-test-public-index` / `finalize` still enforce full PyPI verification.
- **Registry scope flag**: Added `--registry {all,pypi,npm}` (`RegistryScope`) to `scripts/registry_state.py` so PyPI-only releases verify completeness against PyPI without blocking on npm.
- **Regression tests**: Updated `tests/test_release_workflow_uv.py` and added scope tests in `tests/test_registry_state.py`.
