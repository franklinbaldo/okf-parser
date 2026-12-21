---
type: Release Note
title: Harden explicit state machines across okf-engine
---

- Fixed UTF-8 byte-slicing panics on lazy list continuation lines, unified `Collector` container stacks, locked and freshness-checked `format_tree`, stripped single leading BOM on frontmatter-less documents, and reused shared canonical YAML key/scalar validators across `yaml.rs` and `format.rs`.
- Separated explicit vs merged YAML mapping keys so `<<:` merge keys support overrides regardless of key order while keeping quoted `"<<"` literal, and restricted implicit null resolution to untagged plain scalars.
- Preserved keep-chomped (`|+`) trailing newlines in `RawDocument` (`FrontmatterBlock`) and `frontmatter::render_document`, checked conflicts before `edit_concept` previews, handled concurrent deletion in `build_candidate_tree`, and tightened `write.rs` typestates (`CommitOutcome`, `PathEditState`, `ApplyPlanResult`, `StagedFile`).
- Fixed `git_commit` delimiter desynchronization against `--- `, closed active `required_fields` tables on fences/H1 and handled BOM/non-`Field` headers in `specs.rs`, rejected non-UTF-8 pack paths and added `CreatedTreeGuard` + bundle locking in `packs.rs` and `specs.rs`, prevented overflow in `search::expanded`, and used `LinkRecord::target_ref` in `graph.rs`.
