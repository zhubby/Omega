# M14 Skills Explainability Report Implementation Plan

> **For agentic workers:** reuse the existing `ContextReport` and ACP status path; do not add new runtime events or execute Skill files.

**Goal:** Make enabled Skills and their effective permissions explainable for each model call.

**Architecture:** Add a serializable `SkillReport` containing the enabled Skill name, description, stable Builder order, hexadecimal SHA-256 digest, and optional `allowed_tools`. Before `RunHandle::start_model`, the driver fills `ContextReport.skills`; the existing store and ACP `session/status` serialization expose it without a new protocol field.

**Constraints:** Only enabled Skills appear in the run report. `SkillCatalog::list()` remains the discovery API. No scripts execute, no original events change, and existing digest-based configuration validation remains authoritative.

## Tasks

- [x] Add a failing test for enabled Skill metadata and permissions.
- [x] Implement serializable `SkillReport` and stable digest rendering.
- [x] Attach reports before model startup and persist through `ContextReport`.
- [x] Update README and runtime design roadmap.
- [x] Run format, Clippy, and workspace tests.
