---
type: Release Note
title: Fix publish.yml resume mode skipping downstream jobs
---

Fixes `.github/workflows/publish.yml` so `workflow_dispatch` runs with `resume_run_id` actually execute `publish`, `publish-npm`, `smoke-test-public-index`, and `finalize` instead of skipping them.

- **Explicit downstream `if:` guards**: Added `!cancelled() && needs.<upstream>.result == 'success'` conditions to `publish`, `publish-npm`, `smoke-test-public-index`, and `finalize` so GitHub Actions' implicit `success()` does not propagate the `skipped` state of `fresh`-only build jobs across `build`.
- **Regression test**: Pinned the four downstream `if:` guards in `tests/test_release_workflow_uv.py`.
