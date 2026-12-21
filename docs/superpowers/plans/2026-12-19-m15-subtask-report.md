# M15 Subtask Tree Report Implementation Plan

> **For agentic workers:** reuse persisted child sessions and the existing ACP read-only pattern; do not introduce new execution behavior.

**Goal:** Make nested subtask state, outcomes, and budget consumption inspectable without side effects.

**Architecture:** Add serializable `SubtaskBudget` and `SubtaskReport` values. `Record::subtask_report()` recursively reads the persisted child map, derives status from phase/lifecycle/terminal events, and returns command-sorted children. `RunHandle::subtask_report()` exposes the same view to SDK hosts. ACP maps `session/subtasks` to the latest root record and returns the snapshot revision.

**Constraints:** The query never starts a model, executes tools, changes revision, retries children, or accepts cross-session Run IDs. Legacy records use `(0, 0)` as the missing root budget default.

## Tasks

- [x] Add failing SDK assertions for nested tree, status, result, and budget usage.
- [x] Persist root scope limits with backward-compatible defaults.
- [x] Implement recursive `SubtaskReport` generation and SDK access.
- [x] Add ACP `session/subtasks` and contract coverage.
- [x] Update README and runtime design roadmap.
- [x] Run format, Clippy, and workspace tests.
